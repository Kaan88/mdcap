//! The tools, their keys, and the options each remembers.
//!
//! The keys are the ones in DESIGN.md's table under Annotating. Each tool keeps its own last
//! options; the colours used last are kept apart, five of them, beside a small fixed set. Both
//! have a text form of one `name=value` a line for the settings file, read leniently: a line
//! that is not understood keeps that option's default, so an older or newer file never stops
//! the overlay.

use super::object::{Colour, Dash, Face, Head, Plate, Redaction};

/// One annotation tool.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Tool {
    /// An arrow.
    Arrow,
    /// A straight line.
    Line,
    /// A rectangle.
    Rectangle,
    /// An ellipse.
    Ellipse,
    /// A freehand stroke.
    Pen,
    /// A multiplied freehand stroke.
    Highlighter,
    /// A text.
    Text,
    /// A numbered marker.
    Step,
    /// A speech bubble.
    Callout,
    /// A redaction.
    Redact,
    /// A spotlight.
    Spotlight,
    /// A magnifier.
    Magnifier,
    /// A measurement.
    Measure,
    /// The colour picker; it draws nothing.
    Picker,
    /// The crop; in the editor only, since on the overlay the selection is the crop.
    Crop,
}

impl Tool {
    /// Every tool, in the toolbar's order (DESIGN.md, After the selection), crop last.
    pub const ALL: [Tool; 15] = [
        Tool::Arrow,
        Tool::Rectangle,
        Tool::Ellipse,
        Tool::Line,
        Tool::Pen,
        Tool::Highlighter,
        Tool::Text,
        Tool::Step,
        Tool::Callout,
        Tool::Redact,
        Tool::Spotlight,
        Tool::Magnifier,
        Tool::Measure,
        Tool::Picker,
        Tool::Crop,
    ];

    /// The key that chooses the tool, as written in the design and the tooltips.
    pub const fn key(self) -> &'static str {
        match self {
            Tool::Arrow => "A",
            Tool::Line => "Shift+A",
            Tool::Rectangle => "R",
            Tool::Ellipse => "E",
            Tool::Pen => "D",
            Tool::Highlighter => "H",
            Tool::Text => "T",
            Tool::Step => "N",
            Tool::Callout => "B",
            Tool::Redact => "X",
            Tool::Spotlight => "G",
            Tool::Magnifier => "M",
            Tool::Measure => "U",
            Tool::Picker => "I",
            Tool::Crop => "K",
        }
    }

    /// The tool's name in the interface.
    pub const fn label(self) -> &'static str {
        match self {
            Tool::Arrow => "Arrow",
            Tool::Line => "Line",
            Tool::Rectangle => "Rectangle",
            Tool::Ellipse => "Ellipse",
            Tool::Pen => "Pen",
            Tool::Highlighter => "Highlighter",
            Tool::Text => "Text",
            Tool::Step => "Step",
            Tool::Callout => "Callout",
            Tool::Redact => "Redact",
            Tool::Spotlight => "Spotlight",
            Tool::Magnifier => "Magnifier",
            Tool::Measure => "Measure",
            Tool::Picker => "Colour picker",
            Tool::Crop => "Crop",
        }
    }

    /// The tool a key chooses: `ch` is the letter, `shift` whether Shift is held. Only `A` with
    /// Shift is a tool of its own; any other letter with Shift is not a tool key.
    pub fn from_key(ch: char, shift: bool) -> Option<Tool> {
        let ch = ch.to_ascii_uppercase();
        if shift {
            return (ch == 'A').then_some(Tool::Line);
        }
        Tool::ALL
            .into_iter()
            .find(|t| t.key().len() == 1 && t.key().starts_with(ch))
    }

    /// Whether the tool is offered on the overlay. Crop is the editor's; on the overlay the
    /// selection is the crop.
    pub const fn on_overlay(self) -> bool {
        !matches!(self, Tool::Crop)
    }

    /// Whether the tool draws an object.
    pub const fn draws(self) -> bool {
        !matches!(self, Tool::Picker | Tool::Crop)
    }
}

/// The red every tool starts with.
pub const RED: Colour = Colour::rgb(0xe5484d);

/// The fixed colours on the options row, after the recent ones.
pub const FIXED: [Colour; 8] = [
    RED,
    Colour::rgb(0xf76b15),
    Colour::rgb(0xffc53d),
    Colour::rgb(0x30a46c),
    Colour::rgb(0x0090ff),
    Colour::rgb(0x8e4ec6),
    Colour::rgb(0x000000),
    Colour::rgb(0xffffff),
];

/// How many recent colours are kept.
pub const RECENT: usize = 5;

/// The colours used last, newest first, at most [`RECENT`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recent {
    colours: Vec<Colour>,
}

impl Recent {
    /// The colours, newest first.
    pub fn colours(&self) -> &[Colour] {
        &self.colours
    }

    /// Puts a colour first; it is not kept twice, and the oldest drops off past [`RECENT`].
    /// The opacity is not part of a recent colour: it is kept opaque.
    pub fn push(&mut self, c: Colour) {
        let c = c.with_alpha(255);
        self.colours.retain(|&o| o != c);
        self.colours.insert(0, c);
        self.colours.truncate(RECENT);
    }

    /// The text form: `#rrggbb` words separated by spaces.
    pub fn to_text(&self) -> String {
        self.colours
            .iter()
            .map(|c| c.to_hex())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Reads the text form, skipping words that are not colours.
    pub fn parse(text: &str) -> Recent {
        let mut r = Recent::default();
        for c in text.split_whitespace().rev().filter_map(Colour::parse) {
            r.push(c);
        }
        r
    }
}

/// The options of the arrow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArrowOptions {
    /// Colour.
    pub colour: Colour,
    /// Width.
    pub width: f32,
    /// Head shape.
    pub head: Head,
    /// Whether a new arrow starts with a bend.
    pub curved: bool,
    /// Shadow.
    pub shadow: bool,
}

/// The options of the line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineOptions {
    /// Colour.
    pub colour: Colour,
    /// Width.
    pub width: f32,
    /// Dash.
    pub dash: Dash,
}

/// The options of the rectangle and the ellipse.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxOptions {
    /// Outline colour, or none.
    pub outline: Option<Colour>,
    /// Fill colour, or none.
    pub fill: Option<Colour>,
    /// Outline width.
    pub width: f32,
    /// Corner radius (rectangle only).
    pub radius: f32,
    /// Dash (rectangle only).
    pub dash: Dash,
}

/// The options of the pen and the highlighter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrokeOptions {
    /// Colour.
    pub colour: Colour,
    /// Width.
    pub width: f32,
}

/// The options of the text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextOptions {
    /// Colour.
    pub colour: Colour,
    /// Size.
    pub size: f32,
    /// Face.
    pub face: Face,
    /// Plate or outline.
    pub plate: Plate,
}

/// The options of the step marker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StepOptions {
    /// Colour.
    pub colour: Colour,
    /// Disc radius.
    pub radius: f32,
    /// Whether dragging from the click draws a pointer.
    pub pointer: bool,
}

/// The options of the callout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalloutOptions {
    /// Bubble colour.
    pub fill: Colour,
    /// Text colour.
    pub colour: Colour,
    /// Text size.
    pub size: f32,
}

/// The options of the redaction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RedactOptions {
    /// Style; solid first.
    pub style: Redaction,
    /// Strength, 1 to 10.
    pub strength: u8,
    /// Solid colour.
    pub colour: Colour,
}

/// The options of the spotlight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpotlightOptions {
    /// Ellipse instead of rectangle.
    pub oval: bool,
    /// How dark the rest gets.
    pub dim: u8,
}

/// The options of the magnifier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MagnifierOptions {
    /// Zoom, 1 to 16.
    pub zoom: f32,
    /// Circle instead of rectangle.
    pub round: bool,
    /// Border colour.
    pub colour: Colour,
}

/// The options of the measure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasureOptions {
    /// Colour.
    pub colour: Colour,
    /// The size of a rectangle instead of a distance and an angle.
    pub area: bool,
}

/// The last options of every tool.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// Arrow.
    pub arrow: ArrowOptions,
    /// Line.
    pub line: LineOptions,
    /// Rectangle.
    pub rectangle: BoxOptions,
    /// Ellipse.
    pub ellipse: BoxOptions,
    /// Pen.
    pub pen: StrokeOptions,
    /// Highlighter.
    pub highlighter: StrokeOptions,
    /// Text.
    pub text: TextOptions,
    /// Step.
    pub step: StepOptions,
    /// Callout.
    pub callout: CalloutOptions,
    /// Redact.
    pub redact: RedactOptions,
    /// Spotlight.
    pub spotlight: SpotlightOptions,
    /// Magnifier.
    pub magnifier: MagnifierOptions,
    /// Measure.
    pub measure: MeasureOptions,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            arrow: ArrowOptions {
                colour: RED,
                width: 4.0,
                head: Head::Filled,
                curved: false,
                shadow: true,
            },
            line: LineOptions {
                colour: RED,
                width: 3.0,
                dash: Dash::Solid,
            },
            rectangle: BoxOptions {
                outline: Some(RED),
                fill: None,
                width: 3.0,
                radius: 4.0,
                dash: Dash::Solid,
            },
            ellipse: BoxOptions {
                outline: Some(RED),
                fill: None,
                width: 3.0,
                radius: 0.0,
                dash: Dash::Solid,
            },
            pen: StrokeOptions {
                colour: RED,
                width: 3.0,
            },
            highlighter: StrokeOptions {
                colour: Colour::rgb(0xffe14d),
                width: 18.0,
            },
            text: TextOptions {
                colour: RED,
                size: 20.0,
                face: Face::Bold,
                plate: Plate::None,
            },
            step: StepOptions {
                colour: RED,
                radius: 14.0,
                pointer: true,
            },
            callout: CalloutOptions {
                fill: Colour::rgb(0xffffff),
                colour: Colour::rgb(0x1c2024),
                size: 16.0,
            },
            redact: RedactOptions {
                style: Redaction::Solid,
                strength: 6,
                colour: Colour::rgb(0x000000),
            },
            spotlight: SpotlightOptions {
                oval: false,
                dim: 150,
            },
            magnifier: MagnifierOptions {
                zoom: 2.0,
                round: true,
                colour: Colour::rgb(0xffffff),
            },
            measure: MeasureOptions {
                colour: Colour::rgb(0x0090ff),
                area: false,
            },
        }
    }
}

impl Options {
    /// The tool's main colour, where it has one.
    pub fn colour(&self, tool: Tool) -> Option<Colour> {
        Some(match tool {
            Tool::Arrow => self.arrow.colour,
            Tool::Line => self.line.colour,
            Tool::Rectangle => self.rectangle.outline.or(self.rectangle.fill)?,
            Tool::Ellipse => self.ellipse.outline.or(self.ellipse.fill)?,
            Tool::Pen => self.pen.colour,
            Tool::Highlighter => self.highlighter.colour,
            Tool::Text => self.text.colour,
            Tool::Step => self.step.colour,
            Tool::Callout => self.callout.fill,
            Tool::Redact => self.redact.colour,
            Tool::Magnifier => self.magnifier.colour,
            Tool::Measure => self.measure.colour,
            Tool::Spotlight | Tool::Picker | Tool::Crop => return None,
        })
    }

    /// Sets the tool's main colour: what clicking a swatch, or `Shift` with the colour picker,
    /// does. A box changes the outline it has, or else its fill keeping the fill's opacity.
    pub fn set_colour(&mut self, tool: Tool, c: Colour) {
        match tool {
            Tool::Arrow => self.arrow.colour = c,
            Tool::Line => self.line.colour = c,
            Tool::Rectangle | Tool::Ellipse => {
                let b = if tool == Tool::Rectangle {
                    &mut self.rectangle
                } else {
                    &mut self.ellipse
                };
                match (&mut b.outline, &mut b.fill) {
                    (Some(o), _) => *o = c,
                    (None, Some(f)) => *f = c.with_alpha(f.a),
                    (None, None) => b.outline = Some(c),
                }
            }
            Tool::Pen => self.pen.colour = c,
            Tool::Highlighter => self.highlighter.colour = c.with_alpha(self.highlighter.colour.a),
            Tool::Text => self.text.colour = c,
            Tool::Step => self.step.colour = c,
            Tool::Callout => self.callout.fill = c,
            Tool::Redact => self.redact.colour = c,
            Tool::Magnifier => self.magnifier.colour = c,
            Tool::Measure => self.measure.colour = c,
            Tool::Spotlight | Tool::Picker | Tool::Crop => {}
        }
    }

    /// The text form, one `tool.option=value` a line.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let mut put = |k: &str, v: String| {
            out.push_str(k);
            out.push('=');
            out.push_str(&v);
            out.push('\n');
        };
        let a = &self.arrow;
        put("arrow.colour", a.colour.to_hex());
        put("arrow.width", num(a.width));
        put("arrow.head", head_word(a.head).into());
        put("arrow.curved", flag(a.curved));
        put("arrow.shadow", flag(a.shadow));
        put("line.colour", self.line.colour.to_hex());
        put("line.width", num(self.line.width));
        put("line.dash", dash_word(self.line.dash).into());
        for (name, b) in [("rectangle", &self.rectangle), ("ellipse", &self.ellipse)] {
            put(&format!("{name}.outline"), opt_colour(b.outline));
            put(&format!("{name}.fill"), opt_colour(b.fill));
            put(&format!("{name}.width"), num(b.width));
            put(&format!("{name}.radius"), num(b.radius));
            put(&format!("{name}.dash"), dash_word(b.dash).into());
        }
        for (name, s) in [("pen", &self.pen), ("highlighter", &self.highlighter)] {
            put(&format!("{name}.colour"), s.colour.to_hex());
            put(&format!("{name}.width"), num(s.width));
        }
        let t = &self.text;
        put("text.colour", t.colour.to_hex());
        put("text.size", num(t.size));
        put("text.face", face_word(t.face).into());
        put("text.plate", plate_text(t.plate));
        put("step.colour", self.step.colour.to_hex());
        put("step.radius", num(self.step.radius));
        put("step.pointer", flag(self.step.pointer));
        put("callout.fill", self.callout.fill.to_hex());
        put("callout.colour", self.callout.colour.to_hex());
        put("callout.size", num(self.callout.size));
        put("redact.style", redaction_word(self.redact.style).into());
        put("redact.strength", self.redact.strength.to_string());
        put("redact.colour", self.redact.colour.to_hex());
        put("spotlight.oval", flag(self.spotlight.oval));
        put("spotlight.dim", self.spotlight.dim.to_string());
        put("magnifier.zoom", num(self.magnifier.zoom));
        put("magnifier.round", flag(self.magnifier.round));
        put("magnifier.colour", self.magnifier.colour.to_hex());
        put("measure.colour", self.measure.colour.to_hex());
        put("measure.area", flag(self.measure.area));
        out
    }

    /// Reads the text form. Lines that are not understood, and values out of range, keep the
    /// default; the rest are taken.
    pub fn parse(text: &str) -> Options {
        let mut o = Options::default();
        for line in text.lines() {
            let Some((key, value)) = line.trim().split_once('=') else {
                continue;
            };
            o.set(key.trim(), value.trim());
        }
        o
    }

    fn set(&mut self, key: &str, v: &str) {
        let colour = || Colour::parse(v);
        let width = || parse_width(v, 0.5, 200.0);
        match key {
            "arrow.colour" => set(&mut self.arrow.colour, colour()),
            "arrow.width" => set(&mut self.arrow.width, width()),
            "arrow.head" => set(&mut self.arrow.head, parse_head(v)),
            "arrow.curved" => set(&mut self.arrow.curved, parse_flag(v)),
            "arrow.shadow" => set(&mut self.arrow.shadow, parse_flag(v)),
            "line.colour" => set(&mut self.line.colour, colour()),
            "line.width" => set(&mut self.line.width, width()),
            "line.dash" => set(&mut self.line.dash, parse_dash(v)),
            "pen.colour" => set(&mut self.pen.colour, colour()),
            "pen.width" => set(&mut self.pen.width, width()),
            "highlighter.colour" => set(&mut self.highlighter.colour, colour()),
            "highlighter.width" => set(&mut self.highlighter.width, width()),
            "text.colour" => set(&mut self.text.colour, colour()),
            "text.size" => set(&mut self.text.size, parse_width(v, 4.0, 400.0)),
            "text.face" => set(&mut self.text.face, parse_face(v)),
            "text.plate" => set(&mut self.text.plate, parse_plate(v)),
            "step.colour" => set(&mut self.step.colour, colour()),
            "step.radius" => set(&mut self.step.radius, parse_width(v, 4.0, 200.0)),
            "step.pointer" => set(&mut self.step.pointer, parse_flag(v)),
            "callout.fill" => set(&mut self.callout.fill, colour()),
            "callout.colour" => set(&mut self.callout.colour, colour()),
            "callout.size" => set(&mut self.callout.size, parse_width(v, 4.0, 400.0)),
            "redact.style" => set(&mut self.redact.style, parse_redaction(v)),
            "redact.strength" => set(
                &mut self.redact.strength,
                v.parse().ok().filter(|s| (1..=10).contains(s)),
            ),
            "redact.colour" => set(&mut self.redact.colour, colour()),
            "spotlight.oval" => set(&mut self.spotlight.oval, parse_flag(v)),
            "spotlight.dim" => set(&mut self.spotlight.dim, v.parse().ok()),
            "magnifier.zoom" => set(&mut self.magnifier.zoom, parse_width(v, 1.0, 16.0)),
            "magnifier.round" => set(&mut self.magnifier.round, parse_flag(v)),
            "magnifier.colour" => set(&mut self.magnifier.colour, colour()),
            "measure.colour" => set(&mut self.measure.colour, colour()),
            "measure.area" => set(&mut self.measure.area, parse_flag(v)),
            _ => {
                let Some((name, field)) = key.split_once('.') else {
                    return;
                };
                let b = match name {
                    "rectangle" => &mut self.rectangle,
                    "ellipse" => &mut self.ellipse,
                    _ => return,
                };
                match field {
                    "outline" => set(&mut b.outline, parse_opt_colour(v)),
                    "fill" => set(&mut b.fill, parse_opt_colour(v)),
                    "width" => set(&mut b.width, width()),
                    "radius" => set(&mut b.radius, parse_width(v, 0.0, 500.0)),
                    "dash" => set(&mut b.dash, parse_dash(v)),
                    _ => {}
                }
            }
        }
    }
}

fn set<T>(slot: &mut T, value: Option<T>) {
    if let Some(v) = value {
        *slot = v;
    }
}

pub(super) fn num(v: f32) -> String {
    format!("{v}")
}

pub(super) fn flag(v: bool) -> String {
    String::from(if v { "1" } else { "0" })
}

pub(super) fn parse_flag(v: &str) -> Option<bool> {
    match v {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

fn parse_width(v: &str, lo: f32, hi: f32) -> Option<f32> {
    v.parse::<f32>()
        .ok()
        .filter(|w| w.is_finite() && *w >= lo && *w <= hi)
}

fn opt_colour(c: Option<Colour>) -> String {
    c.map_or_else(|| String::from("none"), |c| c.to_hex())
}

fn parse_opt_colour(v: &str) -> Option<Option<Colour>> {
    if v == "none" {
        Some(None)
    } else {
        Colour::parse(v).map(Some)
    }
}

pub(super) fn head_word(h: Head) -> &'static str {
    match h {
        Head::Filled => "filled",
        Head::Open => "open",
        Head::Dot => "dot",
    }
}

pub(super) fn parse_head(v: &str) -> Option<Head> {
    Some(match v {
        "filled" => Head::Filled,
        "open" => Head::Open,
        "dot" => Head::Dot,
        _ => return None,
    })
}

pub(super) fn dash_word(d: Dash) -> &'static str {
    match d {
        Dash::Solid => "solid",
        Dash::Dashed => "dashed",
        Dash::Dotted => "dotted",
    }
}

pub(super) fn parse_dash(v: &str) -> Option<Dash> {
    Some(match v {
        "solid" => Dash::Solid,
        "dashed" => Dash::Dashed,
        "dotted" => Dash::Dotted,
        _ => return None,
    })
}

pub(super) fn face_word(f: Face) -> &'static str {
    match f {
        Face::Sans => "sans",
        Face::Bold => "bold",
        Face::Mono => "mono",
    }
}

pub(super) fn parse_face(v: &str) -> Option<Face> {
    Some(match v {
        "sans" => Face::Sans,
        "bold" => Face::Bold,
        "mono" => Face::Mono,
        _ => return None,
    })
}

pub(super) fn plate_text(p: Plate) -> String {
    match p {
        Plate::None => String::from("none"),
        Plate::Back(c) => format!("back:{}", c.to_hex()),
        Plate::Outline(c) => format!("outline:{}", c.to_hex()),
    }
}

pub(super) fn parse_plate(v: &str) -> Option<Plate> {
    if v == "none" {
        return Some(Plate::None);
    }
    let (kind, colour) = v.split_once(':')?;
    let c = Colour::parse(colour)?;
    match kind {
        "back" => Some(Plate::Back(c)),
        "outline" => Some(Plate::Outline(c)),
        _ => None,
    }
}

pub(super) fn redaction_word(r: Redaction) -> &'static str {
    match r {
        Redaction::Solid => "solid",
        Redaction::Pixelate => "pixelate",
        Redaction::Blur => "blur",
    }
}

pub(super) fn parse_redaction(v: &str) -> Option<Redaction> {
    Some(match v {
        "solid" => Redaction::Solid,
        "pixelate" => Redaction::Pixelate,
        "blur" => Redaction::Blur,
        _ => return None,
    })
}

#[cfg(test)]
#[path = "tool_tests.rs"]
mod tests;
