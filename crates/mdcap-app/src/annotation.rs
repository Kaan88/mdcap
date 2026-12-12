use mdcap_clip::{FormatId, Formats, Pixels};
use mdcap_library::annotations::{Crop, Document, Geometry, MAX_POINTS, Object, Point, Redaction};
use mdshared_text::image::Image;
use mdshared_ui::{
    gfx::{Face, Painter, Rect},
    theme::Palette,
};

#[path = "annotation/text.rs"]
mod text;
pub(crate) use text::prompt;

pub(crate) fn shift_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
    // SAFETY: Queries the keyboard state for the current UI message queue.
    unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 }
}

pub(crate) fn picture_formats(
    image: &Image,
    png: Vec<u8>,
) -> Result<Vec<(FormatId, Vec<u8>)>, String> {
    let pixels =
        Pixels::new(image.width, image.height, &image.rgba).ok_or("Invalid screenshot pixels")?;
    Ok(Formats::picture_with_png(&pixels, png))
}

pub(crate) fn note_thumbnail(image: &Image) -> Option<Image> {
    image.scaled_to_fit(308, 171)
}

/// The files the clipboard advertises now, for the handoff sweeper: a file that is still on
/// the clipboard is never deleted, and an unreadable clipboard deletes nothing.
pub(crate) fn advertised() -> std::io::Result<Vec<std::path::PathBuf>> {
    mdcap_capture::clipboard_files().map_err(std::io::Error::other)
}

pub(crate) fn copy_file(path: &std::path::Path) -> Result<(), String> {
    mdcap_capture::publish_clipboard(&file_formats(path)?).map_err(|e| e.to_string())
}

pub(crate) fn file_formats(path: &std::path::Path) -> Result<Vec<(FormatId, Vec<u8>)>, String> {
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let path = path
        .to_str()
        .ok_or("The file path cannot be represented as text")?;
    Formats::files(&[path]).map_err(|e| format!("Invalid clipboard file path: {e:?}"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tool {
    #[default]
    Select,
    Arrow,
    Line,
    Rectangle,
    Ellipse,
    Pen,
    Highlighter,
    Text,
    Crop,
    Eyedropper,
    Redact,
    Step,
    Callout,
    Spotlight,
    Magnifier,
    Measure,
}

impl Tool {
    pub(crate) fn key(ch: char, shift: bool) -> Option<Self> {
        Some(match (ch, shift) {
            ('v', false) => Self::Select,
            ('a', false) => Self::Arrow,
            ('a', true) => Self::Line,
            ('r', false) => Self::Rectangle,
            ('e', false) => Self::Ellipse,
            ('d', false) => Self::Pen,
            ('h', false) => Self::Highlighter,
            ('t', false) => Self::Text,
            ('k', false) => Self::Crop,
            ('i', _) => Self::Eyedropper,
            ('x', _) => Self::Redact,
            ('n', false) => Self::Step,
            ('b', false) => Self::Callout,
            ('g', false) => Self::Spotlight,
            ('m', false) => Self::Magnifier,
            ('u', false) => Self::Measure,
            _ => return None,
        })
    }

    /// The tool that draws a shape of this kind, for the M4 kinds whose options differ from
    /// width and text size.
    fn of(shape: &Geometry) -> Option<Self> {
        Some(match shape {
            Geometry::Redact { .. } => Self::Redact,
            Geometry::Step { .. } => Self::Step,
            Geometry::Callout { .. } => Self::Callout,
            Geometry::Spotlight { .. } => Self::Spotlight,
            Geometry::Magnifier { .. } => Self::Magnifier,
            Geometry::Measure { .. } => Self::Measure,
            _ => return None,
        })
    }

    /// How many values each of the tool's two options cycles through.
    fn counts(self) -> (usize, usize) {
        match self {
            Self::Redact => (Redaction::ALL.len(), BLOCKS.len()),
            Self::Spotlight => (2, DIMS.len()),
            Self::Magnifier => (ZOOMS.len(), 1),
            Self::Measure => (WIDTHS.len(), 2),
            _ => (WIDTHS.len(), SIZES.len()),
        }
    }

    /// The labels of the tool's two options; a tool without a second option shows one.
    fn labels(self, style: Style) -> [Option<String>; 2] {
        let (first, second) = match self {
            Self::Redact => (
                match Redaction::ALL[style.width] {
                    Redaction::Solid => "Solid",
                    Redaction::Pixelate => "Pixelate",
                    Redaction::Blur => "Blur",
                }
                .into(),
                format!("Block {}", BLOCKS[style.font]),
            ),
            Self::Step => return [None, Some(format!("Size {}", STEPS[style.font]))],
            Self::Callout => return [None, Some(format!("Size {}", SIZES[style.font]))],
            Self::Spotlight => (
                if style.width == 1 { "Oval" } else { "Rect" }.into(),
                format!("Dim {}%", DIMS[style.font]),
            ),
            Self::Magnifier => return [Some(format!("Zoom {}x", ZOOMS[style.width])), None],
            Self::Measure => (
                format!("Width {}", WIDTHS[style.width]),
                if style.font == 1 { "Area" } else { "Distance" }.into(),
            ),
            _ => (
                format!("Width {}", WIDTHS[style.width]),
                format!("Size {}", SIZES[style.font]),
            ),
        };
        [Some(first), Some(second)]
    }

    /// Applies the tool's options to a shape it drew.
    fn apply(self, style: Style, shape: &mut Geometry) {
        match shape {
            Geometry::Redact {
                block, style: kind, ..
            } if self == Self::Redact => {
                *kind = Redaction::ALL[style.width];
                *block = BLOCKS[style.font];
            }
            Geometry::Step { size, .. } if self == Self::Step => *size = STEPS[style.font],
            Geometry::Callout { size, .. } if self == Self::Callout => *size = SIZES[style.font],
            Geometry::Spotlight { dim, oval, .. } if self == Self::Spotlight => {
                *oval = style.width == 1;
                *dim = DIMS[style.font];
            }
            Geometry::Magnifier {
                from, to, at, zoom, ..
            } if self == Self::Magnifier => {
                *zoom = ZOOMS[style.width];
                *at = loupe_centre(*from, *to, *zoom);
            }
            Geometry::Measure { width, area, .. } if self == Self::Measure => {
                *width = WIDTHS[style.width];
                *area = style.font == 1;
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Tool(Tool),
    Colour([u8; 3]),
    Width,
    Size,
    Undo,
    Redo,
    Delete,
    Duplicate,
    Forward,
    Backward,
    File,
    Drag,
}

const TOOLS: [(Tool, &str); 16] = [
    (Tool::Select, "Select"),
    (Tool::Arrow, "Arrow"),
    (Tool::Line, "Line"),
    (Tool::Rectangle, "Rect"),
    (Tool::Ellipse, "Ellipse"),
    (Tool::Pen, "Pen"),
    (Tool::Highlighter, "Marker"),
    (Tool::Text, "Text"),
    (Tool::Crop, "Crop"),
    (Tool::Eyedropper, "Pick"),
    (Tool::Redact, "Redact"),
    (Tool::Step, "Step"),
    (Tool::Callout, "Callout"),
    (Tool::Spotlight, "Spotlight"),
    (Tool::Magnifier, "Magnify"),
    (Tool::Measure, "Measure"),
];
const COLOURS: [[u8; 3]; 6] = [
    [229, 57, 53],
    [255, 225, 40],
    [0, 164, 83],
    [47, 110, 235],
    [255; 3],
    [25; 3],
];
const WIDTHS: [f32; 6] = [2., 4., 8., 14., 24., 38.];
const SIZES: [f32; 6] = [14., 18., 24., 32., 48., 72.];
const BLOCKS: [f32; 4] = [8., 12., 16., 24.];
const STEPS: [f32; 6] = [20., 26., 32., 40., 52., 64.];
const DIMS: [f32; 4] = [40., 60., 75., 90.];
const ZOOMS: [f32; 3] = [2., 3., 4.];
pub(crate) const PANEL_H: f32 = 57.;

#[derive(Clone, Copy)]
enum Gesture {
    Draw(usize),
    Move(usize, Point),
    Resize(usize, Point, Point),
    Crop(Point, Point),
}

pub(crate) struct Session {
    pub document: Document,
    pub tool: Tool,
    pub colour: [u8; 3],
    pub use_sample: bool,
    styles: [Style; TOOLS.len()],
    selected: Option<usize>,
    undo: Vec<Document>,
    redo: Vec<Document>,
    gesture: Option<Gesture>,
    start: Option<Document>,
    error: Option<String>,
}

#[derive(Clone, Copy)]
struct Style {
    colour: [u8; 3],
    width: usize,
    font: usize,
}

impl Session {
    pub(crate) fn new(document: Document) -> Self {
        let mut styles = [Style {
            colour: COLOURS[0],
            width: 1,
            font: 2,
        }; TOOLS.len()];
        styles[Tool::Highlighter as usize] = Style {
            colour: COLOURS[1],
            width: 4,
            font: 2,
        };
        // Redaction starts solid, the only kind that is certain; it and the spotlight start
        // dark, and the measure starts thin.
        styles[Tool::Redact as usize] = Style {
            colour: COLOURS[5],
            width: 0,
            font: 1,
        };
        styles[Tool::Spotlight as usize] = Style {
            colour: COLOURS[5],
            width: 0,
            font: 1,
        };
        styles[Tool::Magnifier as usize].width = 0;
        styles[Tool::Measure as usize] = Style {
            colour: COLOURS[0],
            width: 0,
            font: 0,
        };
        Self {
            document,
            tool: Tool::Select,
            colour: styles[0].colour,
            use_sample: false,
            styles,
            selected: None,
            undo: Vec::new(),
            redo: Vec::new(),
            gesture: None,
            start: None,
            error: None,
        }
    }

    fn select_tool(&mut self, tool: Tool) {
        self.cancel();
        self.tool = tool;
        self.colour = self.styles[tool as usize].colour;
        if tool != Tool::Select {
            self.selected = None;
        }
        if tool != Tool::Eyedropper {
            self.use_sample = false;
        }
    }

    /// The tool whose options the panel shows and changes: the selected object's own tool for
    /// the M4 kinds, so their options can be changed after they are drawn.
    fn options_tool(&self) -> Tool {
        match self.selected.and_then(|i| self.document.objects.get(i)) {
            Some(object) if self.tool == Tool::Select => {
                Tool::of(&object.shape).unwrap_or(self.tool)
            }
            _ => self.tool,
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.gesture.is_some()
    }

    pub(crate) fn command(&mut self, cmd: Command) {
        self.cancel();
        let old = self.document.clone();
        match cmd {
            Command::Tool(tool) => self.select_tool(tool),
            Command::Colour(colour) => {
                self.colour = colour;
                self.styles[self.tool as usize].colour = colour;
                if let Some(object) = self.selected.and_then(|i| self.document.objects.get_mut(i)) {
                    object.colour = colour;
                }
            }
            Command::Width | Command::Size => {
                let tool = self.options_tool();
                let (widths, sizes) = tool.counts();
                let style = &mut self.styles[tool as usize];
                if cmd == Command::Width {
                    style.width = (style.width + 1) % widths;
                } else {
                    style.font = (style.font + 1) % sizes;
                }
                let style = *style;
                if let Some(object) = self.selected.and_then(|i| self.document.objects.get_mut(i)) {
                    tool.apply(style, &mut object.shape);
                    match &mut object.shape {
                        Geometry::Text { size, .. } if cmd == Command::Size => {
                            *size = SIZES[style.font]
                        }
                        Geometry::Arrow { width, .. }
                        | Geometry::Line { width, .. }
                        | Geometry::Rectangle { width, .. }
                        | Geometry::Ellipse { width, .. }
                        | Geometry::Pen { width, .. }
                        | Geometry::Highlighter { width, .. }
                            if cmd == Command::Width =>
                        {
                            *width = WIDTHS[style.width]
                        }
                        _ => {}
                    }
                }
            }
            Command::Undo | Command::Redo => {
                let (from, to) = if cmd == Command::Undo {
                    (&mut self.undo, &mut self.redo)
                } else {
                    (&mut self.redo, &mut self.undo)
                };
                if let Some(document) = from.pop() {
                    to.push(std::mem::replace(&mut self.document, document));
                    self.selected = None;
                }
                return;
            }
            Command::Delete => {
                if let Some(i) = self.selected.take() {
                    self.document.objects.remove(i);
                }
            }
            Command::Duplicate => {
                if let Some(i) = self.selected {
                    let mut copy = self.document.objects[i].clone();
                    copy.shape.transform(|[x, y]| [x + 8., y + 8.]);
                    self.selected = Some(self.document.objects.len());
                    self.document.objects.push(copy);
                }
            }
            Command::Forward | Command::Backward => {
                if let Some(i) = self.selected {
                    let last = self.document.objects.len() - 1;
                    let next = if cmd == Command::Forward {
                        (i + 1).min(last)
                    } else {
                        i.saturating_sub(1)
                    };
                    self.document.objects.swap(i, next);
                    self.selected = Some(next);
                }
            }
            Command::File | Command::Drag => {}
        }
        self.record(old);
    }

    fn record(&mut self, previous: Document) {
        if previous == self.document {
            return;
        }
        if let Err(error) = self.document.validate_edit() {
            self.document = previous;
            self.selected = None;
            self.error = Some(error.to_string());
            return;
        }
        self.redo.clear();
        if self.undo.len() == 32 {
            self.undo.remove(0);
        }
        self.undo.push(previous);
    }

    pub(crate) fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    pub(crate) fn cancel(&mut self) {
        self.gesture = None;
        if let Some(document) = self.start.take() {
            self.document = document;
            self.selected = None;
        }
    }

    pub(crate) fn handle(&self) -> Option<(Point, Point)> {
        if let Some(Gesture::Crop(a, b)) = self.gesture {
            return Some(sorted(a, b));
        }
        self.selected
            .and_then(|i| self.document.objects.get(i))
            .map(|o| o.shape.bounds())
    }

    fn hit(&self, point: Point, tolerance: f32) -> Option<usize> {
        self.document
            .objects
            .iter()
            .rposition(|o| o.shape.hit(point, tolerance))
    }

    pub(crate) fn edit_text(
        &mut self,
        point: Point,
        tolerance: f32,
        input: impl FnOnce(&str) -> Option<String>,
    ) {
        let old = self.document.clone();
        if self.tool == Tool::Callout {
            if let Some(text) = input("").filter(|text| !text.is_empty()) {
                let size = SIZES[self.styles[Tool::Callout as usize].font];
                self.selected = Some(self.document.objects.len());
                self.document.objects.push(Object {
                    colour: self.colour,
                    shape: callout(point, text, size),
                });
            }
        } else if self.tool == Tool::Text {
            if let Some(text) = input("").filter(|text| !text.is_empty()) {
                self.selected = Some(self.document.objects.len());
                self.document.objects.push(Object {
                    colour: self.colour,
                    shape: Geometry::Text {
                        at: point,
                        text,
                        size: SIZES[self.styles[Tool::Text as usize].font],
                    },
                });
            }
        } else if let Some(i) = self.hit(point, tolerance)
            && let Geometry::Text { text, .. } | Geometry::Callout { text, .. } =
                &mut self.document.objects[i].shape
            && let Some(value) = input(text)
        {
            self.selected = Some(i);
            *text = value;
        }
        self.record(old);
    }

    pub(crate) fn press(&mut self, point: Point, tolerance: f32) {
        self.cancel();
        let style = self.styles[self.tool as usize];
        let width = WIDTHS[style.width];
        let from = point;
        let to = point;
        let shape = match self.tool {
            Tool::Select => {
                if let Some(i) = self.selected
                    && let Some((a, b)) = self.handle()
                    && (point[0] - b[0]).hypot(point[1] - b[1]) <= tolerance
                {
                    self.start = Some(self.document.clone());
                    self.gesture = Some(Gesture::Resize(i, a, b));
                } else {
                    self.selected = self.hit(point, tolerance);
                    if let Some(i) = self.selected {
                        self.start = Some(self.document.clone());
                        self.gesture = Some(Gesture::Move(i, point));
                    }
                }
                return;
            }
            Tool::Crop => {
                self.start = Some(self.document.clone());
                self.gesture = Some(Gesture::Crop(point, point));
                return;
            }
            Tool::Arrow => Geometry::Arrow { from, to, width },
            Tool::Line => Geometry::Line { from, to, width },
            Tool::Rectangle => Geometry::Rectangle { from, to, width },
            Tool::Ellipse => Geometry::Ellipse { from, to, width },
            Tool::Pen => Geometry::Pen {
                points: vec![point],
                width,
            },
            Tool::Highlighter => Geometry::Highlighter {
                points: vec![point],
                width,
            },
            Tool::Redact => Geometry::Redact {
                from,
                to,
                block: BLOCKS[style.font],
                style: Redaction::ALL[style.width],
            },
            Tool::Step => Geometry::Step {
                at: point,
                number: self.next_step(),
                size: STEPS[style.font],
                pointer: None,
            },
            Tool::Spotlight => Geometry::Spotlight {
                from,
                to,
                dim: DIMS[style.font],
                oval: style.width == 1,
            },
            Tool::Magnifier => Geometry::Magnifier {
                from,
                to,
                at: loupe_centre(from, to, ZOOMS[style.width]),
                zoom: ZOOMS[style.width],
            },
            Tool::Measure => Geometry::Measure {
                from,
                to,
                area: style.font == 1,
                width,
            },
            Tool::Text | Tool::Callout | Tool::Eyedropper => return,
        };
        let i = self.document.objects.len();
        if i >= 4096 {
            self.error = Some("This screenshot already has 4,096 annotation objects".into());
            return;
        }
        self.start = Some(self.document.clone());
        self.document.objects.push(Object {
            colour: self.colour,
            shape,
        });
        self.selected = Some(i);
        self.gesture = Some(Gesture::Draw(i));
    }

    pub(crate) fn moved(&mut self, point: Point, straight: bool) {
        match self.gesture {
            Some(Gesture::Draw(i)) => match &mut self.document.objects[i].shape {
                Geometry::Arrow { to, .. }
                | Geometry::Line { to, .. }
                | Geometry::Rectangle { to, .. }
                | Geometry::Ellipse { to, .. }
                | Geometry::Redact { to, .. }
                | Geometry::Spotlight { to, .. }
                | Geometry::Measure { to, .. } => *to = point,
                Geometry::Magnifier { from, to, at, zoom } => {
                    *to = point;
                    *at = loupe_centre(*from, *to, *zoom);
                }
                // Dragging away from a step gives it a pointer to what it marks.
                Geometry::Step {
                    at, size, pointer, ..
                } => {
                    *pointer = ((point[0] - at[0]).hypot(point[1] - at[1]) > *size * 0.75)
                        .then_some(point);
                }
                Geometry::Highlighter { points, .. } if straight => {
                    points.truncate(1);
                    let first = points[0];
                    let horizontal = (point[0] - first[0]).abs() >= (point[1] - first[1]).abs();
                    points.push(if horizontal {
                        [point[0], first[1]]
                    } else {
                        [first[0], point[1]]
                    });
                }
                Geometry::Pen { points, .. } | Geometry::Highlighter { points, .. } => {
                    if points.len() < MAX_POINTS && points.last() != Some(&point) {
                        points.push(point);
                    }
                }
                Geometry::Text { .. } | Geometry::Callout { .. } => {}
            },
            Some(Gesture::Move(i, origin)) => {
                let mut shape = self.start.as_ref().unwrap().objects[i].shape.clone();
                shape.transform(|[x, y]| [x + point[0] - origin[0], y + point[1] - origin[1]]);
                self.document.objects[i].shape = shape;
            }
            Some(Gesture::Resize(i, low, high)) => {
                let mut shape = self.start.as_ref().unwrap().objects[i].shape.clone();
                if let Geometry::Text { size, .. } = &mut shape {
                    *size =
                        (*size * (point[1] - low[1]) / (high[1] - low[1]).max(1.)).clamp(1., 512.);
                } else {
                    shape.transform(|mut p| {
                        for axis in 0..2 {
                            let span = high[axis] - low[axis];
                            p[axis] = if span.abs() < 0.01 {
                                p[axis] + point[axis] - high[axis]
                            } else {
                                low[axis] + (p[axis] - low[axis]) * (point[axis] - low[axis]) / span
                            };
                        }
                        p
                    });
                }
                self.document.objects[i].shape = shape;
            }
            Some(Gesture::Crop(a, _)) => self.gesture = Some(Gesture::Crop(a, point)),
            None => {}
        }
    }

    pub(crate) fn release(&mut self) {
        if let Some(Gesture::Crop(a, b)) = self.gesture {
            let (a, b) = sorted(a, b);
            let (x, y) = (a[0].floor() as u32, a[1].floor() as u32);
            let width = (b[0].ceil() as u32).saturating_sub(x);
            let height = (b[1].ceil() as u32).saturating_sub(y);
            if width > 1 && height > 1 {
                self.document.crop = Some(Crop {
                    x,
                    y,
                    width,
                    height,
                });
            }
        }
        // A click with a frame tool draws nothing rather than an invisible object.
        if let Some(Gesture::Draw(i)) = self.gesture
            && let Some(object) = self.document.objects.get(i)
            && let Geometry::Redact { from, to, .. }
            | Geometry::Spotlight { from, to, .. }
            | Geometry::Magnifier { from, to, .. }
            | Geometry::Measure { from, to, .. } = object.shape
            && (to[0] - from[0]).abs() < 2.
            && (to[1] - from[1]).abs() < 2.
        {
            self.document.objects.remove(i);
            self.selected = None;
        }
        self.gesture = None;
        if let Some(previous) = self.start.take() {
            self.record(previous);
        }
    }

    /// The number the next step marker takes: one more than the highest so far.
    fn next_step(&self) -> u32 {
        let highest = self.document.objects.iter().filter_map(|o| match o.shape {
            Geometry::Step { number, .. } => Some(number),
            _ => None,
        });
        highest.max().unwrap_or(0).saturating_add(1).min(9999)
    }

    pub(crate) fn set_sample(&mut self, colour: [u8; 3]) {
        for style in &mut self.styles {
            style.colour = colour;
        }
        self.colour = colour;
    }

    #[cfg(test)]
    fn command_labels(&self) -> Vec<String> {
        self.cells(Rect::new(0., 0., 1000., PANEL_H), true)
            .into_iter()
            .map(|(_, label, _)| label)
            .collect()
    }

    fn cells(&self, rect: Rect, editor: bool) -> Vec<(Command, String, Rect)> {
        let n = if editor { TOOLS.len() } else { 8 };
        let mut cells = vec![];
        let mut row = |items: Vec<(Command, String)>, y: f32| {
            let width = rect.w / items.len() as f32;
            cells.extend(items.into_iter().enumerate().map(|(i, (id, label))| {
                (
                    id,
                    label,
                    Rect::new(rect.x + i as f32 * width, y, width, 27.),
                )
            }));
        };
        let mut options: Vec<_> = COLOURS
            .into_iter()
            .map(|c| (Command::Colour(c), String::new()))
            .collect();
        let tool = self.options_tool();
        let [width, size] = tool.labels(self.styles[tool as usize]);
        options.extend(width.map(|label| (Command::Width, label)));
        options.extend(size.map(|label| (Command::Size, label)));
        options.extend([
            (Command::Undo, "Undo".into()),
            (Command::Redo, "Redo".into()),
            (Command::Delete, "Delete".into()),
            (Command::Backward, "Back".into()),
            (Command::Forward, "Front".into()),
        ]);
        row(options, rect.y);
        let mut tools: Vec<_> = TOOLS[..n]
            .iter()
            .map(|&(tool, label)| (Command::Tool(tool), label.into()))
            .collect();
        tools.extend([
            (Command::File, "Copy file".into()),
            (Command::Drag, "Drag file".into()),
        ]);
        row(tools, rect.y + 29.);
        cells
    }

    pub(crate) fn hit_panel(&self, rect: Rect, editor: bool, x: f32, y: f32) -> Option<Command> {
        if !rect.contains(x, y) {
            return None;
        }
        self.cells(rect, editor)
            .into_iter()
            .find(|(_, _, cell)| cell.contains(x, y))
            .map(|(cmd, _, _)| cmd)
    }

    pub(crate) fn draw_panel(&self, p: &mut Painter, pal: &Palette, rect: Rect, editor: bool) {
        p.fill(rect, pal.bar);
        for (cmd, label, cell) in self.cells(rect, editor) {
            let cell = Rect::new(cell.x + 1., cell.y + 1., (cell.w - 2.).max(0.), cell.h - 2.);
            let active = cmd == Command::Tool(self.tool);
            if let Command::Colour(colour) = cmd {
                p.rbox(
                    cell,
                    4.,
                    if colour == self.colour {
                        pal.text
                    } else {
                        pal.field
                    },
                );
                let swatch = Rect::new(cell.cx() - 7., cell.cy() - 7., 14., 14.);
                p.rbox(swatch, 3., colour);
            } else {
                p.rbox(cell, 4., if active { pal.accent } else { pal.field });
                let clip = p.clip(cell);
                p.text_center(
                    Face::Ui,
                    11.,
                    cell,
                    &label,
                    if active { pal.on_accent } else { pal.text },
                );
                p.restore(clip);
            }
        }
    }
}

/// Where a magnifier's loupe goes: beside the source, on its right.
fn loupe_centre(from: Point, to: Point, zoom: f32) -> Point {
    let (low, high) = sorted(from, to);
    let w = (high[0] - low[0]).round() * zoom;
    [high[0] + 12. + w / 2., (low[1] + high[1]) / 2.]
}

/// A callout placed by a click: the bubble sized roughly to the text, its tail pointing down
/// and left from it to the click.
fn callout(point: Point, text: String, size: f32) -> Geometry {
    let pad = (size * 0.6).max(4.);
    let longest = text.lines().map(|l| l.chars().count()).max().unwrap_or(1) as f32;
    let width = (longest * size * 0.55 + 2. * pad).clamp(size * 3., size * 18.);
    let per_line = ((width - 2. * pad) / (size * 0.55)).max(1.);
    let lines: f32 = text
        .lines()
        .map(|l| (l.chars().count() as f32 / per_line).ceil().max(1.))
        .sum::<f32>()
        .max(1.);
    let height = lines * size * 1.3 + 2. * pad;
    let from = [point[0] + size, point[1] - height - size * 1.5];
    Geometry::Callout {
        from,
        to: [from[0] + width, from[1] + height],
        tip: point,
        text,
        size,
    }
}

fn sorted(a: Point, b: Point) -> (Point, Point) {
    (
        [a[0].min(b[0]), a[1].min(b[1])],
        [a[0].max(b[0]), a[1].max(b[1])],
    )
}

#[cfg(test)]
pub(crate) struct TestDirectory(std::path::PathBuf);

#[cfg(test)]
impl TestDirectory {
    pub(crate) fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "mdcap-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create test directory: {error}"),
            }
        }
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_an_object_and_cropping_are_independent_undo_steps() {
        let mut edit = Session::new(Document::default());
        edit.command(Command::Tool(Tool::Rectangle));
        edit.press([4., 4.], 6.);
        edit.moved([30., 22.], false);
        edit.release();
        let original = edit.document.clone();
        edit.command(Command::Tool(Tool::Select));
        edit.press([10., 10.], 6.);
        edit.moved([15., 18.], false);
        edit.release();
        assert_eq!(edit.handle(), Some(([9., 12.], [35., 30.])));
        edit.press([35., 30.], 6.);
        edit.moved([44., 38.], false);
        edit.release();
        let resized = edit.document.clone();
        assert_eq!(edit.handle(), Some(([9., 12.], [44., 38.])));
        edit.command(Command::Tool(Tool::Crop));
        edit.press([7., 9.], 6.);
        edit.moved([61., 47.], false);
        edit.release();
        let cropped = edit.document.clone();
        edit.command(Command::Undo);
        assert_eq!(edit.document, resized);
        edit.command(Command::Undo);
        edit.command(Command::Undo);
        assert_eq!(edit.document, original);
        for _ in 0..3 {
            edit.command(Command::Redo);
        }
        assert_eq!(edit.document, cropped);
    }

    #[test]
    fn selecting_uses_the_visible_shape_and_limits_reject_only_one_edit() {
        let line = Geometry::Line {
            from: [0., 0.],
            to: [48., 48.],
            width: 2.,
        };
        assert!(line.hit([25., 24.], 2.));
        assert!(!line.hit([4., 35.], 2.));
        let shape = Object {
            colour: [128; 3],
            shape: line,
        };
        let mut edit = Session::new(Document {
            crop: None,
            objects: vec![shape; 4096],
        });
        edit.command(Command::Tool(Tool::Pen));
        edit.press([4., 8.], 3.);
        assert!(!edit.active());
        assert!(edit.take_error().unwrap().contains("4,096"));
        edit.command(Command::Tool(Tool::Select));
        edit.press([8., 8.], 2.);
        edit.release();
        edit.command(Command::Delete);
        assert_eq!(edit.document.objects.len(), 4095);
        edit.command(Command::Tool(Tool::Pen));
        edit.press([4., 8.], 3.);
        edit.release();
        assert_eq!(edit.document.objects.len(), 4096);
        let long = Object {
            colour: [128; 3],
            shape: Geometry::Text {
                at: [5., 8.],
                text: "\\".repeat(mdcap_library::annotations::MAX_TEXT_BYTES),
                size: 18.,
            },
        };
        assert!(
            Document {
                crop: None,
                objects: vec![long; 550]
            }
            .validate_edit()
            .unwrap_err()
            .to_string()
            .contains("4 MiB")
        );
    }

    #[test]
    fn the_new_tools_draw_number_and_keep_their_options() {
        let mut edit = Session::new(Document::default());
        for (key, shift, tool) in [
            ('x', false, Tool::Redact),
            ('x', true, Tool::Redact),
            ('n', false, Tool::Step),
            ('b', false, Tool::Callout),
            ('g', false, Tool::Spotlight),
            ('m', false, Tool::Magnifier),
            ('u', false, Tool::Measure),
        ] {
            assert_eq!(Tool::key(key, shift), Some(tool));
        }

        // Redaction starts solid and dark; a click alone draws nothing.
        edit.command(Command::Tool(Tool::Redact));
        assert_eq!(edit.colour, COLOURS[5]);
        edit.press([10., 10.], 6.);
        edit.release();
        assert!(edit.document.objects.is_empty());
        assert!(edit.command_labels().contains(&"Solid".to_string()));
        edit.press([10., 10.], 6.);
        edit.moved([50., 30.], false);
        edit.release();
        edit.command(Command::Width);
        assert!(matches!(
            edit.document.objects[0].shape,
            Geometry::Redact {
                style: Redaction::Pixelate,
                ..
            }
        ));

        // Steps count up from the highest, and a drag away gives one a pointer.
        edit.command(Command::Tool(Tool::Step));
        for x in [20., 60.] {
            edit.press([x, 80.], 6.);
            edit.release();
        }
        edit.press([100., 80.], 6.);
        edit.moved([160., 120.], false);
        edit.release();
        let steps: Vec<_> = edit
            .document
            .objects
            .iter()
            .filter_map(|o| match o.shape {
                Geometry::Step {
                    number, pointer, ..
                } => Some((number, pointer)),
                _ => None,
            })
            .collect();
        assert_eq!(steps, [(1, None), (2, None), (3, Some([160., 120.]))]);

        // A callout is placed by a click with its text, and edited like text.
        edit.command(Command::Tool(Tool::Callout));
        edit.edit_text([200., 200.], 6., |_| Some("Click here".into()));
        let Geometry::Callout { tip, from, to, .. } = edit.document.objects[4].shape.clone() else {
            panic!("no callout");
        };
        assert_eq!(tip, [200., 200.]);
        assert!(from[0] < to[0] && from[1] < to[1] && to[1] < tip[1]);
        edit.command(Command::Tool(Tool::Select));
        edit.edit_text(
            [(from[0] + to[0]) / 2., (from[1] + to[1]) / 2.],
            6.,
            |old| {
                assert_eq!(old, "Click here");
                Some("Then here".into())
            },
        );
        assert!(matches!(
            &edit.document.objects[4].shape,
            Geometry::Callout { text, .. } if text == "Then here"
        ));

        // The magnifier's loupe follows the source; zoom changes on the selected magnifier.
        edit.command(Command::Tool(Tool::Magnifier));
        edit.press([300., 300.], 6.);
        edit.moved([320., 310.], false);
        edit.release();
        let Geometry::Magnifier { at, .. } = edit.document.objects[5].shape else {
            panic!("no magnifier");
        };
        assert_eq!(at, [352., 305.]);
        edit.command(Command::Tool(Tool::Select));
        edit.press([310., 300.], 6.);
        edit.release();
        assert!(edit.command_labels().contains(&"Zoom 2x".to_string()));
        edit.command(Command::Width);
        assert!(matches!(
            edit.document.objects[5].shape,
            Geometry::Magnifier {
                zoom: 3.,
                at: [362., 305.],
                ..
            }
        ));

        // Spotlight and measure take their options and pass the object file's checks.
        edit.command(Command::Tool(Tool::Spotlight));
        edit.command(Command::Width);
        edit.press([400., 400.], 6.);
        edit.moved([460., 440.], false);
        edit.release();
        edit.command(Command::Tool(Tool::Measure));
        edit.command(Command::Size);
        edit.press([0., 500.], 6.);
        edit.moved([80., 560.], false);
        edit.release();
        let kinds = &edit.document.objects[6..];
        assert!(matches!(
            kinds[0].shape,
            Geometry::Spotlight { oval: true, .. }
        ));
        assert!(matches!(
            kinds[1].shape,
            Geometry::Measure { area: true, .. }
        ));
        edit.document.validate_edit().unwrap();
        assert_eq!(edit.document.objects.len(), 8);

        // Undo takes back one object at a time.
        edit.command(Command::Undo);
        assert_eq!(edit.document.objects.len(), 7);
    }
}
