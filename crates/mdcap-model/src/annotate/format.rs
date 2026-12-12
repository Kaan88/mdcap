//! `objects.txt`: a capture's annotations as text, written by hand so a person can read it.
//!
//! ```text
//! #mdcap-objects 1
//! crop 10 20 300 200
//! arrow 1 from=10,20 to=120,80 bend=0 colour=#e5484d width=4 head=filled shadow=1
//! text 2 at=40,40 colour=#e5484d size=20 face=bold plate=none extent=86,26 text=Click\shere
//! ```
//!
//! As in the journal, the example separates fields with spaces; the file uses tabs. The first
//! line names the format and its version. `crop` is optional. Every other line is one object in
//! drawing order: its kind, its id, then `name=value` fields in any order. Points are `x,y`,
//! frames `x,y,w,h`, a stroke's points `x,y;x,y;...`, colours `#rrggbb` or `#rrggbbaa`. Text
//! values escape backslash, tab, line feed, carriage return and space as `\\`, `\t`, `\n`, `\r`
//! and `\s`, so a value is one word. Numbers are written in the shortest form that reads back
//! exactly.
//!
//! Reading is lenient where it can be safe and strict where it cannot. A field this version does
//! not know is kept with its object and written back. A line of a kind this version does not
//! know is kept verbatim and written back after the others (it is not drawn). A line whose known
//! fields are missing or wrong, or whose values are out of range, is *damaged*: it is counted and
//! left out, never guessed at. A file of a newer version is refused as a whole, so that an older
//! version never writes over it.
//!
//! Writing the file is the caller's (to a temporary file, flushed, renamed over the old one).

use std::collections::HashMap;

use super::doc::Document;
use super::object::{
    Arrow, Boxed, Callout, Colour, Frame, Line, Magnifier, Measure, ObjId, Object, P, Redact,
    Shape, Spotlight, Step, Stroke, Text,
};
use super::tool::{
    dash_word, face_word, flag, head_word, num, parse_dash, parse_face, parse_flag, parse_head,
    parse_plate, parse_redaction, plate_text, redaction_word,
};
use crate::geom::Rect;

/// The format this version writes.
pub const VERSION: u32 = 1;

const MAGIC: &str = "#mdcap-objects";

/// The most bytes a text value may have; a longer one makes its line damaged.
pub const MAX_TEXT: usize = 64 * 1024;

/// What reading a file gave.
#[derive(Clone, Debug, Default)]
pub struct Loaded {
    /// The objects, in drawing order.
    pub objects: Vec<Object>,
    /// The crop, if the file has one.
    pub crop: Option<Rect>,
    /// Lines of kinds this version does not know, kept to be written back.
    pub unknown: Vec<String>,
    /// How many lines were damaged and left out.
    pub damaged: usize,
}

impl Loaded {
    /// The document these objects make, with no history.
    pub fn document(&self) -> Document {
        Document::from_parts(self.objects.clone(), self.crop)
    }
}

/// Why a whole file was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileError {
    /// The first line is not this format's.
    NotObjects,
    /// The file was written by a newer version; it must not be written over.
    Newer(u32),
}

/// Reads a whole file.
pub fn decode(text: &str) -> Result<Loaded, FileError> {
    let mut lines = text.lines();
    let header = lines.next().ok_or(FileError::NotObjects)?;
    let mut head = header.split('\t');
    if head.next() != Some(MAGIC) {
        return Err(FileError::NotObjects);
    }
    let version: u32 = head
        .next()
        .and_then(|v| v.trim().parse().ok())
        .ok_or(FileError::NotObjects)?;
    if version > VERSION {
        return Err(FileError::Newer(version));
    }
    let mut out = Loaded::default();
    let mut seen = std::collections::HashSet::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let mut fields = line.split('\t');
        let kind = fields.next().unwrap_or_default();
        if kind == "crop" {
            match parse_crop(&fields.collect::<Vec<_>>()) {
                Some(r) if out.crop.is_none() => out.crop = Some(r),
                _ => out.damaged += 1,
            }
            continue;
        }
        if !KINDS.contains(&kind) {
            if kind.is_empty() || kind.starts_with('#') {
                out.damaged += 1;
            } else {
                out.unknown.push(String::from(line));
            }
            continue;
        }
        match decode_object(kind, fields) {
            Some(object) if seen.insert(object.id) => out.objects.push(object),
            _ => out.damaged += 1,
        }
    }
    Ok(out)
}

/// Writes a whole file: the document's objects and crop, then the unknown lines kept from
/// reading.
pub fn encode(doc: &Document, unknown: &[String]) -> String {
    let mut out = format!("{MAGIC}\t{VERSION}\n");
    if let Some(r) = doc.crop() {
        out.push_str(&format!("crop\t{}\t{}\t{}\t{}\n", r.x, r.y, r.w, r.h));
    }
    for o in doc.objects() {
        out.push_str(&encode_object(o));
        out.push('\n');
    }
    for line in unknown {
        out.push_str(line);
        out.push('\n');
    }
    out
}

const KINDS: [&str; 13] = [
    "arrow",
    "line",
    "rectangle",
    "ellipse",
    "pen",
    "highlighter",
    "text",
    "step",
    "callout",
    "redact",
    "spotlight",
    "magnifier",
    "measure",
];

/// One object as a line, without the line feed.
pub fn encode_object(o: &Object) -> String {
    let mut f: Vec<(&str, String)> = Vec::new();
    match &o.shape {
        Shape::Arrow(a) => {
            f.push(("from", pt(a.from)));
            f.push(("to", pt(a.to)));
            f.push(("bend", num(a.bend)));
            f.push(("colour", a.colour.to_hex()));
            f.push(("width", num(a.width)));
            f.push(("head", head_word(a.head).into()));
            f.push(("shadow", flag(a.shadow)));
        }
        Shape::Line(l) => {
            f.push(("from", pt(l.from)));
            f.push(("to", pt(l.to)));
            f.push(("colour", l.colour.to_hex()));
            f.push(("width", num(l.width)));
            f.push(("dash", dash_word(l.dash).into()));
        }
        Shape::Rectangle(b) | Shape::Ellipse(b) => {
            f.push(("frame", fr(b.frame)));
            f.push(("outline", opt_colour(b.outline)));
            f.push(("fill", opt_colour(b.fill)));
            f.push(("width", num(b.width)));
            f.push(("radius", num(b.radius)));
            f.push(("dash", dash_word(b.dash).into()));
        }
        Shape::Pen(s) | Shape::Highlighter(s) => {
            f.push(("colour", s.colour.to_hex()));
            f.push(("width", num(s.width)));
            f.push((
                "points",
                s.points
                    .iter()
                    .map(|&p| pt(p))
                    .collect::<Vec<_>>()
                    .join(";"),
            ));
        }
        Shape::Text(t) => {
            f.push(("at", pt(t.at)));
            f.push(("colour", t.colour.to_hex()));
            f.push(("size", num(t.size)));
            f.push(("face", face_word(t.face).into()));
            f.push(("plate", plate_text(t.plate)));
            f.push(("extent", pair(t.extent)));
            f.push(("text", escape(&t.text)));
        }
        Shape::Step(s) => {
            f.push(("at", pt(s.at)));
            f.push(("number", s.number.to_string()));
            f.push(("colour", s.colour.to_hex()));
            f.push(("radius", num(s.radius)));
            f.push(("pointer", s.pointer.map_or_else(|| "none".into(), pt)));
            f.push(("note", escape(&s.note)));
            f.push(("note-extent", pair(s.note_extent)));
        }
        Shape::Callout(c) => {
            f.push(("frame", fr(c.frame)));
            f.push(("tip", pt(c.tip)));
            f.push(("fill", c.fill.to_hex()));
            f.push(("colour", c.colour.to_hex()));
            f.push(("size", num(c.size)));
            f.push(("text", escape(&c.text)));
        }
        Shape::Redact(r) => {
            f.push(("frame", fr(r.frame)));
            f.push(("style", redaction_word(r.style).into()));
            f.push(("strength", r.strength.to_string()));
            f.push(("colour", r.colour.to_hex()));
        }
        Shape::Spotlight(s) => {
            f.push(("frame", fr(s.frame)));
            f.push(("oval", flag(s.oval)));
            f.push(("dim", s.dim.to_string()));
        }
        Shape::Magnifier(m) => {
            f.push(("source", fr(m.source)));
            f.push(("at", pt(m.at)));
            f.push(("zoom", num(m.zoom)));
            f.push(("round", flag(m.round)));
            f.push(("colour", m.colour.to_hex()));
        }
        Shape::Measure(Measure::Distance { from, to, colour }) => {
            f.push(("from", pt(*from)));
            f.push(("to", pt(*to)));
            f.push(("colour", colour.to_hex()));
        }
        Shape::Measure(Measure::Area { frame, colour }) => {
            f.push(("frame", fr(*frame)));
            f.push(("colour", colour.to_hex()));
        }
    }
    let mut line = format!("{}\t{}", o.shape.kind(), o.id.0);
    for (k, v) in f {
        line.push('\t');
        line.push_str(k);
        line.push('=');
        line.push_str(&v);
    }
    for e in &o.extra {
        line.push('\t');
        line.push_str(e);
    }
    line
}

fn decode_object<'a>(kind: &str, mut fields: impl Iterator<Item = &'a str>) -> Option<Object> {
    let id: u32 = fields.next()?.parse().ok().filter(|&i| i > 0)?;
    let mut map: HashMap<&str, &str> = HashMap::new();
    let mut extra = Vec::new();
    for field in fields {
        let (k, v) = field.split_once('=')?;
        if known(kind, k) {
            if map.insert(k, v).is_some() {
                return None;
            }
        } else {
            extra.push(String::from(field));
        }
    }
    let m = Fields(map);
    let shape = match kind {
        "arrow" => Shape::Arrow(Arrow {
            from: m.pt("from")?,
            to: m.pt("to")?,
            bend: m.num("bend")?,
            colour: m.colour("colour")?,
            width: m.num("width")?,
            head: parse_head(m.get("head")?)?,
            shadow: parse_flag(m.get("shadow")?)?,
        }),
        "line" => Shape::Line(Line {
            from: m.pt("from")?,
            to: m.pt("to")?,
            colour: m.colour("colour")?,
            width: m.num("width")?,
            dash: parse_dash(m.get("dash")?)?,
        }),
        "rectangle" | "ellipse" => {
            let b = Boxed {
                frame: m.frame("frame")?,
                outline: m.opt_colour("outline")?,
                fill: m.opt_colour("fill")?,
                width: m.num("width")?,
                radius: m.num("radius")?,
                dash: parse_dash(m.get("dash")?)?,
            };
            if kind == "rectangle" {
                Shape::Rectangle(b)
            } else {
                Shape::Ellipse(b)
            }
        }
        "pen" | "highlighter" => {
            let points = m
                .get("points")?
                .split(';')
                .map(parse_pt)
                .collect::<Option<Vec<_>>>()?;
            let s = Stroke {
                points,
                colour: m.colour("colour")?,
                width: m.num("width")?,
            };
            if kind == "pen" {
                Shape::Pen(s)
            } else {
                Shape::Highlighter(s)
            }
        }
        "text" => Shape::Text(Text {
            at: m.pt("at")?,
            text: m.text("text")?,
            colour: m.colour("colour")?,
            size: m.num("size")?,
            face: parse_face(m.get("face")?)?,
            plate: parse_plate(m.get("plate")?)?,
            extent: m.pair("extent")?,
        }),
        "step" => Shape::Step(Step {
            at: m.pt("at")?,
            number: m.get("number")?.parse().ok()?,
            colour: m.colour("colour")?,
            radius: m.num("radius")?,
            pointer: match m.get("pointer")? {
                "none" => None,
                v => Some(parse_pt(v)?),
            },
            note: m.text("note")?,
            note_extent: m.pair("note-extent")?,
        }),
        "callout" => Shape::Callout(Callout {
            frame: m.frame("frame")?,
            tip: m.pt("tip")?,
            text: m.text("text")?,
            fill: m.colour("fill")?,
            colour: m.colour("colour")?,
            size: m.num("size")?,
        }),
        "redact" => Shape::Redact(Redact {
            frame: m.frame("frame")?,
            style: parse_redaction(m.get("style")?)?,
            strength: m.get("strength")?.parse().ok()?,
            colour: m.colour("colour")?,
        }),
        "spotlight" => Shape::Spotlight(Spotlight {
            frame: m.frame("frame")?,
            oval: parse_flag(m.get("oval")?)?,
            dim: m.get("dim")?.parse().ok()?,
        }),
        "magnifier" => Shape::Magnifier(Magnifier {
            source: m.frame("source")?,
            at: m.pt("at")?,
            zoom: m.num("zoom")?,
            round: parse_flag(m.get("round")?)?,
            colour: m.colour("colour")?,
        }),
        "measure" => match (m.get("frame"), m.get("from")) {
            (Some(_), None) => Shape::Measure(Measure::Area {
                frame: m.frame("frame")?,
                colour: m.colour("colour")?,
            }),
            (None, Some(_)) => Shape::Measure(Measure::Distance {
                from: m.pt("from")?,
                to: m.pt("to")?,
                colour: m.colour("colour")?,
            }),
            _ => return None,
        },
        _ => return None,
    };
    shape.is_sane().then_some(Object {
        id: ObjId(id),
        shape,
        extra,
    })
}

/// Whether a field name belongs to this version's form of a kind.
fn known(kind: &str, key: &str) -> bool {
    let names: &[&str] = match kind {
        "arrow" => &["from", "to", "bend", "colour", "width", "head", "shadow"],
        "line" => &["from", "to", "colour", "width", "dash"],
        "rectangle" | "ellipse" => &["frame", "outline", "fill", "width", "radius", "dash"],
        "pen" | "highlighter" => &["colour", "width", "points"],
        "text" => &["at", "colour", "size", "face", "plate", "extent", "text"],
        "step" => &[
            "at",
            "number",
            "colour",
            "radius",
            "pointer",
            "note",
            "note-extent",
        ],
        "callout" => &["frame", "tip", "fill", "colour", "size", "text"],
        "redact" => &["frame", "style", "strength", "colour"],
        "spotlight" => &["frame", "oval", "dim"],
        "magnifier" => &["source", "at", "zoom", "round", "colour"],
        "measure" => &["from", "to", "frame", "colour"],
        _ => &[],
    };
    names.contains(&key)
}

struct Fields<'a>(HashMap<&'a str, &'a str>);

impl Fields<'_> {
    fn get(&self, k: &str) -> Option<&str> {
        self.0.get(k).copied()
    }
    fn num(&self, k: &str) -> Option<f32> {
        parse_num(self.get(k)?)
    }
    fn pt(&self, k: &str) -> Option<P> {
        parse_pt(self.get(k)?)
    }
    fn pair(&self, k: &str) -> Option<(f32, f32)> {
        parse_pt(self.get(k)?).map(|p| (p.x, p.y))
    }
    fn frame(&self, k: &str) -> Option<Frame> {
        let v: Vec<f32> = self
            .get(k)?
            .split(',')
            .map(parse_num)
            .collect::<Option<_>>()?;
        match v[..] {
            [x, y, w, h] if w >= 0.0 && h >= 0.0 => Some(Frame::new(x, y, w, h)),
            _ => None,
        }
    }
    fn colour(&self, k: &str) -> Option<Colour> {
        Colour::parse(self.get(k)?)
    }
    fn opt_colour(&self, k: &str) -> Option<Option<Colour>> {
        match self.get(k)? {
            "none" => Some(None),
            v => Colour::parse(v).map(Some),
        }
    }
    fn text(&self, k: &str) -> Option<String> {
        let v = self.get(k)?;
        if v.len() > MAX_TEXT * 2 {
            return None;
        }
        unescape(v).filter(|t| t.len() <= MAX_TEXT)
    }
}

fn parse_num(v: &str) -> Option<f32> {
    v.parse::<f32>().ok().filter(|n| n.is_finite())
}

fn parse_pt(v: &str) -> Option<P> {
    let (x, y) = v.split_once(',')?;
    Some(P::new(parse_num(x)?, parse_num(y)?))
}

fn parse_crop(fields: &[&str]) -> Option<Rect> {
    let v: Vec<i32> = fields
        .iter()
        .map(|f| f.parse().ok())
        .collect::<Option<_>>()?;
    match v[..] {
        [x, y, w, h] if w > 0 && h > 0 => Some(Rect::new(x, y, w, h)),
        _ => None,
    }
}

fn pt(p: P) -> String {
    format!("{},{}", num(p.x), num(p.y))
}

fn pair(v: (f32, f32)) -> String {
    format!("{},{}", num(v.0), num(v.1))
}

fn fr(f: Frame) -> String {
    format!("{},{},{},{}", num(f.x), num(f.y), num(f.w), num(f.h))
}

fn opt_colour(c: Option<Colour>) -> String {
    c.map_or_else(|| String::from("none"), |c| c.to_hex())
}

/// A text value as one word.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            ' ' => out.push_str("\\s"),
            c => out.push(c),
        }
    }
    out
}

/// The text a word stands for, or `None` for a backslash that starts no known escape.
pub fn unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        out.push(match chars.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            's' => ' ',
            _ => return None,
        });
    }
    Some(out)
}

#[cfg(test)]
#[path = "format_tests.rs"]
mod tests;
