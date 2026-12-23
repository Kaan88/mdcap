use mdcap_clip::{FormatId, Formats, Pixels};
use mdcap_draw::{
    dock, icons,
    toolbar::{Art, Group, Item},
};
use mdcap_library::annotations::{
    self, Crop, Document, Geometry, MAX_POINTS, Object, Point, Redaction,
};
use mdshared_text::image::Image;
use mdshared_ui::glyph;

#[path = "annotation/text.rs"]
mod text;
pub(crate) use text::prompt;
#[path = "annotation/pointer.rs"]
pub(crate) mod pointer;

pub(crate) fn shift_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
    // SAFETY: Queries the keyboard state for the current UI message queue.
    unsafe { GetKeyState(i32::from(VK_SHIFT.0)) < 0 }
}

/// Whether Space is held: a press then moves the picture.
pub(crate) fn space_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SPACE};
    // SAFETY: Queries the keyboard state for the current UI message queue.
    unsafe { GetKeyState(i32::from(VK_SPACE.0)) < 0 }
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
    copy_files(&[path])
}

pub(crate) fn copy_files(paths: &[&std::path::Path]) -> Result<(), String> {
    mdcap_capture::publish_clipboard(&files_formats(paths)?).map_err(|e| e.to_string())
}

pub(crate) fn file_formats(path: &std::path::Path) -> Result<Vec<(FormatId, Vec<u8>)>, String> {
    files_formats(&[path])
}

fn files_formats(paths: &[&std::path::Path]) -> Result<Vec<(FormatId, Vec<u8>)>, String> {
    let texts = paths
        .iter()
        .map(|path| {
            let path = mdcap_capture::plain_path(path).map_err(|e| e.to_string())?;
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| "The file path cannot be represented as text".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    Formats::files(&texts).map_err(|e| format!("Invalid clipboard file path: {e:?}"))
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

    /// The tool's icon and its tooltip, with its key.
    pub(crate) fn face(self) -> (&'static str, &'static str) {
        match self {
            Self::Select => (icons::SELECT, "Select · V"),
            Self::Arrow => (icons::ARROW, "Arrow · A"),
            Self::Line => (icons::LINE, "Line · Shift+A"),
            Self::Rectangle => (icons::RECT, "Rectangle · R"),
            Self::Ellipse => (icons::ELLIPSE, "Ellipse · E"),
            Self::Pen => (icons::PEN, "Pen · D"),
            Self::Highlighter => (icons::MARKER, "Highlighter · H"),
            Self::Text => (icons::TEXT, "Text · T"),
            Self::Crop => (icons::CROP, "Crop · K"),
            Self::Eyedropper => (icons::PICK, "Pick a colour · I, Shift+I to draw with it"),
            Self::Redact => (icons::REDACT, "Redact · X"),
            Self::Step => (icons::STEP, "Step number · N"),
            Self::Callout => (icons::CALLOUT, "Callout · B"),
            Self::Spotlight => (icons::SPOTLIGHT, "Spotlight · G"),
            Self::Magnifier => (icons::MAGNIFIER, "Magnifier · M"),
            Self::Measure => (icons::MEASURE, "Measure · U"),
        }
    }

    /// The tool that draws a shape of this kind, of every kind.
    fn drew(shape: &Geometry) -> Self {
        match shape {
            Geometry::Arrow { .. } => Self::Arrow,
            Geometry::Line { .. } => Self::Line,
            Geometry::Rectangle { .. } => Self::Rectangle,
            Geometry::Ellipse { .. } => Self::Ellipse,
            Geometry::Pen { .. } => Self::Pen,
            Geometry::Highlighter { .. } => Self::Highlighter,
            Geometry::Text { .. } => Self::Text,
            shape => Self::of(shape).unwrap_or(Self::Select),
        }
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

    /// The tool's style with its options read from a shape it drew, so the panel shows that
    /// object's own values and a press cycles on from them.
    fn read(self, shape: &Geometry, mut style: Style) -> Style {
        match *shape {
            Geometry::Redact {
                block, style: kind, ..
            } if self == Self::Redact => {
                style.width = Redaction::ALL.iter().position(|&k| k == kind).unwrap_or(0);
                style.font = nearest(&BLOCKS, block);
            }
            Geometry::Step { size, .. } if self == Self::Step => style.font = nearest(&STEPS, size),
            Geometry::Callout { size, .. } if self == Self::Callout => {
                style.font = nearest(&SIZES, size)
            }
            Geometry::Spotlight { dim, oval, .. } if self == Self::Spotlight => {
                style.width = usize::from(oval);
                style.font = nearest(&DIMS, dim);
            }
            Geometry::Magnifier { zoom, .. } if self == Self::Magnifier => {
                style.width = nearest(&ZOOMS, zoom)
            }
            Geometry::Measure { width, area, .. } if self == Self::Measure => {
                style.width = nearest(&WIDTHS, width);
                style.font = usize::from(area);
            }
            // The plain kinds show the object's own width or size to the tool that drew it
            // and to Select, so a pick starts from what is on screen.
            Geometry::Arrow { width, .. }
            | Geometry::Line { width, .. }
            | Geometry::Rectangle { width, .. }
            | Geometry::Ellipse { width, .. }
            | Geometry::Pen { width, .. }
            | Geometry::Highlighter { width, .. }
                if self == Self::Select || self == Self::drew(shape) =>
            {
                style.width = nearest(&WIDTHS, width)
            }
            Geometry::Text { size, .. } if self == Self::Select || self == Self::Text => {
                style.font = nearest(&SIZES, size)
            }
            _ => {}
        }
        style
    }

    /// Applies the option that `cmd` changed to a shape the tool drew, leaving the other one.
    fn apply(self, style: Style, cmd: Command, shape: &mut Geometry, visible: Option<Frame>) {
        let first = cmd.first();
        match shape {
            Geometry::Redact {
                block, style: kind, ..
            } if self == Self::Redact => {
                if first {
                    *kind = Redaction::ALL[style.width];
                } else {
                    *block = BLOCKS[style.font];
                }
            }
            Geometry::Step { size, .. } if self == Self::Step && !first => {
                *size = STEPS[style.font]
            }
            Geometry::Callout { size, .. } if self == Self::Callout && !first => {
                *size = SIZES[style.font];
                refit(shape, visible);
            }
            Geometry::Spotlight { dim, oval, .. } if self == Self::Spotlight => {
                if first {
                    *oval = style.width == 1;
                } else {
                    *dim = DIMS[style.font];
                }
            }
            Geometry::Magnifier {
                from, to, at, zoom, ..
            } if self == Self::Magnifier && first => {
                *zoom = ZOOMS[style.width];
                *at = loupe_centre(*from, *to, *zoom, visible);
            }
            Geometry::Measure { width, area, .. } if self == Self::Measure => {
                if first {
                    *width = WIDTHS[style.width];
                } else {
                    *area = style.font == 1;
                }
            }
            _ => {}
        }
    }
}

/// The index of the table value nearest to `value`.
fn nearest(table: &[f32], value: f32) -> usize {
    (0..table.len())
        .min_by(|&a, &b| {
            (table[a] - value)
                .abs()
                .total_cmp(&(table[b] - value).abs())
        })
        .unwrap_or(0)
}

/// The picture's visible part in document points: its low and high corners.
pub(crate) type Frame = (Point, Point);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Tool(Tool),
    Colour([u8; 3]),
    /// Sets one of the tool's two options (first: width, style, shape or zoom; second: size,
    /// block, dim or what a measure shows) to the value at an index.
    Pick(Slot, usize),
    Undo,
    Redo,
    Delete,
    Duplicate,
    Forward,
    Backward,
    File,
    Drag,
    /// Shows or hides the mouse pointer. Whoever has its picture does it, with
    /// [`Session::toggle_pointer`].
    Pointer,
    /// Read the text of the picture as it is shown, or leave that mode again.
    Recognise,
    /// An item of the text mode's options row.
    Text(crate::recognise::TextCommand),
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
impl Command {
    /// Whether an option command changes the tool's first option.
    fn first(self) -> bool {
        matches!(self, Self::Pick(Slot::First, _))
    }
}

/// The colours of the options row. The first is what the tools start with.
const COLOURS: [([u8; 3], &str); 6] = [
    ([0xE5, 0x48, 0x4D], "Red"),
    ([0xF2, 0xA3, 0x1B], "Amber"),
    ([0x2E, 0x9E, 0x5B], "Green"),
    ([0x2F, 0x7B, 0xF6], "Blue"),
    (BLACK, "Black"),
    ([255; 3], "White"),
];
const BLACK: [u8; 3] = [0x15, 0x17, 0x1A];
/// What the highlighter starts with, in amber's place in its row.
const YELLOW: [u8; 3] = [255, 225, 40];
const WIDTHS: [f32; 6] = [2., 4., 8., 14., 24., 38.];
const SIZES: [f32; 6] = [14., 18., 24., 32., 48., 72.];
const BLOCKS: [f32; 4] = [8., 12., 16., 24.];
const STEPS: [f32; 6] = [20., 26., 32., 40., 52., 64.];
const DIMS: [f32; 4] = [40., 60., 75., 90.];
const ZOOMS: [f32; 3] = [2., 3., 4.];

#[derive(Clone, Copy)]
enum Gesture {
    Draw(usize),
    Move(usize, Point),
    /// An object, the corner that stays and the one that is dragged, as they were.
    Resize(usize, Point, Point),
    /// One end of a line, a step's pointer or a callout's tail.
    End(usize, End),
    Crop(Point, Point),
}

/// A point of an object that is dragged by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    From,
    To,
}

/// A place of the selected object to drag it by.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Handle {
    at: Point,
    /// The corner across, for one that sizes the object; none for an end.
    across: Option<Point>,
    end: End,
}

/// What an item of the editor's dock is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockKey {
    Do(Command),
    /// The "More tools" cell and the options' "…" cell.
    MoreTools,
    MoreOptions,
    /// "+": a colour that is not in the row.
    Custom,
}

pub(crate) struct Session {
    pub document: Document,
    pub tool: Tool,
    pub colour: [u8; 3],
    pub use_sample: bool,
    /// The whole picture's size, so a loupe or a callout is placed where it shows.
    pub picture: Option<[f32; 2]>,
    /// The overlay shows the pointer over a selection that annotation has not frozen yet.
    pub pointer_waits: bool,
    /// The host's text mode is on: its item is lit in place of the tool's.
    pub reading: bool,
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
            colour: COLOURS[0].0,
            width: 1,
            font: 2,
        }; TOOLS.len()];
        styles[Tool::Highlighter as usize] = Style {
            colour: YELLOW,
            width: 4,
            font: 2,
        };
        // Redaction starts solid, the only kind that is certain; it and the spotlight start
        // dark, and the measure starts thin.
        styles[Tool::Redact as usize] = Style {
            colour: BLACK,
            width: 0,
            font: 1,
        };
        styles[Tool::Spotlight as usize] = Style {
            colour: BLACK,
            width: 0,
            font: 1,
        };
        styles[Tool::Magnifier as usize].width = 0;
        styles[Tool::Measure as usize] = Style {
            colour: COLOURS[0].0,
            width: 0,
            font: 0,
        };
        Self {
            document,
            tool: Tool::Select,
            colour: styles[0].colour,
            use_sample: false,
            picture: None,
            pointer_waits: false,
            reading: false,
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

    /// The style the panel shows for `tool`: the selected object's own options when it is one
    /// of that tool's objects.
    fn tool_style(&self, tool: Tool) -> Style {
        let style = self.styles[tool as usize];
        match self.selected.and_then(|i| self.document.objects.get(i)) {
            Some(object) => tool.read(&object.shape, style),
            None => style,
        }
    }

    /// The part of the picture that shows: the crop, or the whole picture when it is known.
    fn visible(&self) -> Option<Frame> {
        if let Some(c) = self.document.crop {
            let low = [c.x as f32, c.y as f32];
            return Some((low, [low[0] + c.width as f32, low[1] + c.height as f32]));
        }
        self.picture.map(|[w, h]| ([0., 0.], [w, h]))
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
                if let Some(object) = self
                    .selected
                    .and_then(|i| self.document.objects.get_mut(i))
                    .filter(|object| !matches!(object.shape, Geometry::Pointer { .. }))
                {
                    object.colour = colour;
                }
            }
            Command::Pick(_, index) => {
                let tool = self.options_tool();
                let (widths, sizes) = tool.counts();
                let mut style = self.tool_style(tool);
                if index >= if cmd.first() { widths } else { sizes } {
                    return;
                }
                // Only the pressed option is remembered for the tool; its other one stays as
                // the tool had it, not as the selected object has it.
                let remembered = &mut self.styles[tool as usize];
                if cmd.first() {
                    style.width = index;
                    remembered.width = index;
                } else {
                    style.font = index;
                    remembered.font = index;
                }
                let visible = self.visible();
                if let Some(object) = self.selected.and_then(|i| self.document.objects.get_mut(i)) {
                    tool.apply(style, cmd, &mut object.shape, visible);
                    match &mut object.shape {
                        Geometry::Text { size, .. } if !cmd.first() => *size = SIZES[style.font],
                        Geometry::Arrow { width, .. }
                        | Geometry::Line { width, .. }
                        | Geometry::Rectangle { width, .. }
                        | Geometry::Ellipse { width, .. }
                        | Geometry::Pen { width, .. }
                        | Geometry::Highlighter { width, .. }
                            if cmd.first() =>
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
                    // A copied step takes the next number, as a new one does.
                    let next = self.next_step();
                    if let Geometry::Step { number, .. } = &mut copy.shape {
                        *number = next;
                    }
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
            Command::File
            | Command::Drag
            | Command::Pointer
            | Command::Recognise
            | Command::Text(_) => {}
        }
        self.record(old);
    }

    /// Nothing selected and no stroke under way: what the picture shows is what is drawn.
    pub(crate) fn rest(&mut self) {
        self.cancel();
        self.selected = None;
    }

    /// Puts a solid redaction over each box, all in one undo step. Answers whether every one
    /// was added; when not, none was. Each is an ordinary object from then on.
    pub(crate) fn redact_all(&mut self, boxes: &[(Point, Point)]) -> bool {
        self.rest();
        let old = self.document.clone();
        let count = old.objects.len() + boxes.len();
        self.document
            .objects
            .extend(boxes.iter().map(|&(from, to)| Object {
                colour: BLACK,
                shape: Geometry::Redact {
                    from,
                    to,
                    block: BLOCKS[1],
                    style: Redaction::ALL[0],
                },
            }));
        self.record(old);
        !boxes.is_empty() && self.document.objects.len() == count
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

    /// Esc with nothing being drawn: lets go of the selected object, else of the tool. False
    /// when there was neither, so Esc goes on to the window.
    pub(crate) fn step_back(&mut self) -> bool {
        if self.selected.take().is_some() {
            return true;
        }
        let held = self.tool != Tool::Select;
        self.select_tool(Tool::Select);
        held
    }

    pub(crate) fn handle(&self) -> Option<(Point, Point)> {
        if let Some(Gesture::Crop(a, b)) = self.gesture {
            return Some(sorted(a, b));
        }
        self.selected
            .and_then(|i| self.document.objects.get(i))
            .map(|o| o.shape.bounds())
    }

    /// The selected object's handles: both ends of a line, the corners of a frame. A tool that
    /// draws many small strokes or marks beside each other shows none, because the next one
    /// often starts at the last one's corner.
    fn grips(&self) -> Vec<Handle> {
        let quiet = matches!(
            self.tool,
            Tool::Pen | Tool::Highlighter | Tool::Text | Tool::Callout | Tool::Step
        );
        let object = self.selected.and_then(|i| self.document.objects.get(i));
        let Some(object) = object.filter(|_| !quiet) else {
            return Vec::new();
        };
        let end = |at, end| Handle {
            at,
            across: None,
            end,
        };
        let corners = |a: Point, b: Point| {
            let (low, high) = sorted(a, b);
            [
                (low, high),
                ([high[0], low[1]], [low[0], high[1]]),
                (high, low),
                ([low[0], high[1]], [high[0], low[1]]),
            ]
            .map(|(at, across)| Handle {
                at,
                across: Some(across),
                end: End::To,
            })
        };
        match &object.shape {
            &Geometry::Arrow { from, to, .. }
            | &Geometry::Line { from, to, .. }
            | &Geometry::Measure { from, to, .. } => vec![end(from, End::From), end(to, End::To)],
            Geometry::Step { pointer, .. } => pointer.iter().map(|at| end(*at, End::To)).collect(),
            &Geometry::Callout { from, to, tip, .. } => {
                let mut all = corners(from, to).to_vec();
                all.push(end(tip, End::To));
                all
            }
            // Text has one size, which its last corner sets.
            shape @ Geometry::Text { .. } => {
                let (low, high) = shape.bounds();
                vec![corners(low, high)[2]]
            }
            &Geometry::Magnifier { from, to, .. } => corners(from, to).to_vec(),
            shape => {
                let (low, high) = shape.bounds();
                corners(low, high).to_vec()
            }
        }
    }

    /// Where the selected object's handles are drawn.
    pub(crate) fn handles(&self) -> Vec<Point> {
        self.grips().iter().map(|handle| handle.at).collect()
    }

    /// The frame drawn round a selected object whose own shape does not show where its corners
    /// are, and round a crop that is being drawn.
    pub(crate) fn outline(&self) -> Option<Frame> {
        if let Some(Gesture::Crop(a, b)) = self.gesture {
            return Some(sorted(a, b));
        }
        let shape = &self.document.objects.get(self.selected?)?.shape;
        let (low, high) = shape.bounds();
        match shape {
            // The bounds are of the points: the ink reaches half its width further.
            Geometry::Pen { width, .. } | Geometry::Highlighter { width, .. } => {
                let r = width / 2.;
                Some(([low[0] - r, low[1] - r], [high[0] + r, high[1] + r]))
            }
            // The bounds have room for the widest letters; most text fills about 0.6 of it.
            Geometry::Text { .. } => Some((low, [low[0] + (high[0] - low[0]) * 0.6, high[1]])),
            Geometry::Step { .. } | Geometry::Ellipse { .. } => Some((low, high)),
            _ => None,
        }
    }

    /// The colour the options show: the selected object's, or the next one's.
    pub(crate) fn shown_colour(&self) -> [u8; 3] {
        self.selected
            .and_then(|i| self.document.objects.get(i))
            .map_or(self.colour, |object| object.colour)
    }

    /// Whether an object is selected.
    pub(crate) fn has_selection(&self) -> bool {
        self.selected.is_some()
    }

    /// Selects the object at a point, for its menu. Whether there is one.
    pub(crate) fn select_at(&mut self, point: Point, tolerance: f32) -> bool {
        self.cancel();
        self.selected = self.hit(point, tolerance);
        self.selected.is_some()
    }

    fn handle_at(&self, point: Point, tolerance: f32) -> Option<(usize, Handle)> {
        let i = self.selected?;
        let far = |handle: &Handle| (handle.at[0] - point[0]).hypot(handle.at[1] - point[1]);
        let near = self
            .grips()
            .into_iter()
            .min_by(|a, b| far(a).total_cmp(&far(b)))?;
        (far(&near) <= tolerance).then_some((i, near))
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
                    shape: callout(point, text, size, self.visible()),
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
            let visible = self.visible();
            refit(&mut self.document.objects[i].shape, visible);
        }
        self.record(old);
    }

    pub(crate) fn press(&mut self, point: Point, tolerance: f32) {
        self.cancel();
        if let Some((i, handle)) = self.handle_at(point, tolerance) {
            self.start = Some(self.document.clone());
            self.gesture = Some(match handle.across {
                Some(corner) => Gesture::Resize(i, corner, handle.at),
                None => Gesture::End(i, handle.end),
            });
            return;
        }
        let style = self.styles[self.tool as usize];
        let width = WIDTHS[style.width];
        let from = point;
        let to = point;
        let shape = match self.tool {
            Tool::Select => {
                self.selected = self.hit(point, tolerance);
                if let Some(i) = self.selected {
                    self.start = Some(self.document.clone());
                    self.gesture = Some(Gesture::Move(i, point));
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
                at: loupe_centre(from, to, ZOOMS[style.width], self.visible()),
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
        let visible = self.visible();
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
                    *at = loupe_centre(*from, *to, *zoom, visible);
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
                Geometry::Text { .. } | Geometry::Callout { .. } | Geometry::Pointer { .. } => {}
            },
            Some(Gesture::Move(i, origin)) => {
                let mut shape = self.start.as_ref().unwrap().objects[i].shape.clone();
                shape.transform(|[x, y]| [x + point[0] - origin[0], y + point[1] - origin[1]]);
                self.replace_loupe(&mut shape);
                self.document.objects[i].shape = shape;
            }
            Some(Gesture::Resize(i, fixed, held)) => {
                let mut shape = self.start.as_ref().unwrap().objects[i].shape.clone();
                if let Geometry::Text { size, .. } = &mut shape {
                    let was = (held[1] - fixed[1]).max(1.);
                    *size = (*size * (point[1] - fixed[1]) / was).clamp(1., 512.);
                } else {
                    shape.transform(|mut p| {
                        for axis in 0..2 {
                            let span = held[axis] - fixed[axis];
                            p[axis] = if span.abs() < 0.01 {
                                p[axis] + point[axis] - held[axis]
                            } else {
                                fixed[axis]
                                    + (p[axis] - fixed[axis]) * (point[axis] - fixed[axis]) / span
                            };
                        }
                        p
                    });
                }
                self.replace_loupe(&mut shape);
                self.document.objects[i].shape = shape;
            }
            Some(Gesture::End(i, end)) => match (&mut self.document.objects[i].shape, end) {
                (
                    Geometry::Arrow { from: p, .. }
                    | Geometry::Line { from: p, .. }
                    | Geometry::Measure { from: p, .. },
                    End::From,
                )
                | (
                    Geometry::Arrow { to: p, .. }
                    | Geometry::Line { to: p, .. }
                    | Geometry::Measure { to: p, .. }
                    | Geometry::Callout { tip: p, .. },
                    End::To,
                ) => *p = point,
                (Geometry::Step { pointer, .. }, End::To) => *pointer = Some(point),
                _ => {}
            },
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
        // A click draws nothing rather than an invisible object: a frame needs both sides,
        // the others some length.
        let empty = |shape: &Geometry| {
            let (w, h, frame) = match *shape {
                Geometry::Redact { from, to, .. }
                | Geometry::Spotlight { from, to, .. }
                | Geometry::Magnifier { from, to, .. } => (to[0] - from[0], to[1] - from[1], true),
                Geometry::Measure { from, to, .. }
                | Geometry::Arrow { from, to, .. }
                | Geometry::Line { from, to, .. }
                | Geometry::Rectangle { from, to, .. }
                | Geometry::Ellipse { from, to, .. } => (to[0] - from[0], to[1] - from[1], false),
                _ => return false,
            };
            let (w, h) = (w.abs() < 2., h.abs() < 2.);
            if frame { w || h } else { w && h }
        };
        if let Some(Gesture::Draw(i)) = self.gesture
            && self
                .document
                .objects
                .get(i)
                .is_some_and(|o| empty(&o.shape))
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
    /// Puts a moved or resized magnifier's loupe back where it fits when the move took it
    /// outside the visible picture; a loupe that still fits stays where it went.
    fn replace_loupe(&self, shape: &mut Geometry) {
        if let Geometry::Magnifier { from, to, at, zoom } = shape
            && let Some(visible) = self.visible()
        {
            let (low, high) = sorted(*from, *to);
            let w = (high[0].ceil() - low[0].floor()) * *zoom;
            let h = (high[1].ceil() - low[1].floor()) * *zoom;
            if !fits(*at, w, h, visible) {
                *at = loupe_centre(*from, *to, *zoom, Some(visible));
            }
        }
    }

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

    /// Picks the value after the chosen one of an option, wrapping round, as pressing the
    /// next segment does.
    #[cfg(test)]
    fn cycle(&mut self, slot: Slot) {
        let tool = self.options_tool();
        let (widths, sizes) = tool.counts();
        let style = self.tool_style(tool);
        let (value, count) = match slot {
            Slot::First => (style.width, widths),
            Slot::Second => (style.font, sizes),
        };
        self.command(Command::Pick(slot, (value + 1) % count));
    }

    /// The tips of the chosen option values, as the toolbar shows them: "Width 4", "Solid".
    #[cfg(test)]
    fn command_labels(&self) -> Vec<String> {
        self.option_groups()
            .into_iter()
            .flat_map(|group| group.items)
            .filter(|item| item.on)
            .map(|item| item.tip)
            .collect()
    }

    /// The tool groups of the toolbar: picking, drawing and the M4 marks, then Undo and Redo.
    /// The overlay has no Crop (its selection is the crop) and no colour pick.
    pub(crate) fn tool_groups(&self, editor: bool) -> Vec<Group<Command>> {
        let item = |tool: Tool| {
            let (icon, tip) = tool.face();
            // In the overlay a plain `x` types a size, so Redact is Shift+X there.
            let tip = if tool == Tool::Redact && !editor {
                "Redact · Shift+X"
            } else {
                tip
            };
            Item::icon(Command::Tool(tool), icon, tip).on(self.tool == tool && !self.reading)
        };
        let mut first = vec![item(Tool::Select)];
        if editor {
            first.extend([item(Tool::Crop), item(Tool::Eyedropper)]);
        }
        first.push(
            Item::icon(Command::Recognise, icons::TEXT_SCAN, "Select text · Ctrl+T")
                .on(self.reading),
        );
        vec![
            Group::new(first),
            Group::new(
                [
                    Tool::Arrow,
                    Tool::Line,
                    Tool::Rectangle,
                    Tool::Ellipse,
                    Tool::Pen,
                    Tool::Highlighter,
                    Tool::Text,
                ]
                .map(item)
                .into(),
            ),
            Group::new(
                [
                    Tool::Step,
                    Tool::Callout,
                    Tool::Redact,
                    Tool::Spotlight,
                    Tool::Magnifier,
                    Tool::Measure,
                ]
                .map(item)
                .into_iter()
                .chain([Item::icon(
                    Command::Pointer,
                    icons::POINTER,
                    "Show or hide the pointer · P",
                )
                .on(self.pointer_shown())])
                .collect(),
            ),
            Group::new(vec![
                Item::icon(Command::Undo, glyph::UNDO, "Undo · Ctrl+Z")
                    .enabled(!self.undo.is_empty()),
                Item::icon(Command::Redo, glyph::REDO, "Redo · Ctrl+Y")
                    .enabled(!self.redo.is_empty()),
            ])
            // A narrow row gives up the marking and then the drawing tools first: they have
            // keys, and an undo with no button is easy to miss.
            .kept(),
        ]
    }

    /// The colours and the options of the tool in use, or of the selected object: only those
    /// the tool uses, each value a direct pick. Crop, the colour pick and Select with nothing
    /// selected have none.
    /// The tool whose options the options row shows, or none when it shows none: the selected
    /// object's kind under Select.
    fn shown_tool(&self) -> Option<Tool> {
        match (
            self.options_tool(),
            self.selected.and_then(|i| self.document.objects.get(i)),
        ) {
            // The pointer has no colour and no size of its own to change.
            (Tool::Select, Some(object)) => {
                Some(Tool::drew(&object.shape)).filter(|&tool| tool != Tool::Select)
            }
            (Tool::Select, None) | (Tool::Crop | Tool::Eyedropper, _) => None,
            (tool, _) => Some(tool),
        }
    }

    /// The options row's caption: the name of what its options change.
    pub(crate) fn options_caption(&self) -> &'static str {
        let tool = self.shown_tool().unwrap_or(self.tool);
        tool.face().1.split(" · ").next().unwrap_or_default()
    }

    pub(crate) fn option_groups(&self) -> Vec<Group<Command>> {
        let tool = self.options_tool();
        let Some(shown) = self.shown_tool() else {
            return Vec::new();
        };
        let style = self.tool_style(tool);
        let colour = self.shown_colour();
        let mut groups = vec![Group::new(swatches(shown, colour))];
        let pick = |slot, i, item: Item<Command>| item.on(slot_value(style, slot) == i);
        let weights = |slot| {
            let mut items = vec![Item::caption("Width")];
            items.extend(WIDTHS.iter().enumerate().map(|(i, w)| {
                pick(
                    slot,
                    i,
                    Item::weight(
                        Command::Pick(slot, i),
                        1.5 + i as f32 * 1.7,
                        format!("Width {w}"),
                    ),
                )
            }));
            Group::joined(items)
        };
        let texts = |slot, caption: &str, values: &[(String, String)]| {
            let mut items = vec![Item::caption(caption)];
            items.extend(values.iter().enumerate().map(|(i, (label, tip))| {
                pick(
                    slot,
                    i,
                    Item::text(Command::Pick(slot, i), label.clone(), tip.clone()),
                )
            }));
            Group::joined(items)
        };
        let numbers = |table: &[f32], name: &str, unit: &str| -> Vec<(String, String)> {
            table
                .iter()
                .map(|v| (format!("{v}{unit}"), format!("{name} {v}{unit}")))
                .collect()
        };
        let words = |list: &[&str]| -> Vec<(String, String)> {
            list.iter()
                .map(|w| (w.to_string(), w.to_string()))
                .collect()
        };
        use Slot::{First, Second};
        match shown {
            Tool::Text | Tool::Callout => {
                groups.push(texts(Second, "Size", &numbers(&SIZES, "Size", "")))
            }
            Tool::Step => groups.push(texts(Second, "Size", &numbers(&STEPS, "Size", ""))),
            Tool::Redact => {
                groups.push(texts(
                    First,
                    "Style",
                    &words(&["Solid", "Pixelate", "Blur"]),
                ));
                groups.push(texts(Second, "Block", &numbers(&BLOCKS, "Block", "")));
            }
            Tool::Spotlight => {
                groups.push(texts(First, "Shape", &words(&["Rect", "Oval"])));
                groups.push(texts(Second, "Dim", &numbers(&DIMS, "Dim", "%")));
            }
            Tool::Magnifier => {
                let zooms: Vec<_> = ZOOMS
                    .iter()
                    .map(|z| (format!("{z}×"), format!("Zoom {z}x")))
                    .collect();
                groups.push(texts(First, "Zoom", &zooms));
            }
            Tool::Measure => {
                groups.push(weights(First));
                groups.push(texts(Second, "Shows", &words(&["Distance", "Area"])));
            }
            _ => groups.push(weights(First)),
        }
        groups
    }

    /// The editor's dock: every tool, and with `options` the options of the tool in use or the
    /// selected object. `open` is the cell whose menu or flyout is open.
    pub(crate) fn dock(&self, options: bool, open: Option<DockKey>) -> dock::Spec<DockKey> {
        let tool = |tool: Tool| {
            let (icon, tip) = tool.face();
            Item::icon(DockKey::Do(Command::Tool(tool)), icon, tip).on(self.tool == tool)
        };
        let mut groups = self.tool_groups(true);
        let history = groups.pop().map_or_else(Vec::new, |g| docked(g.items));
        dock::Spec {
            tools: vec![
                [Tool::Select, Tool::Crop].map(tool).into(),
                [
                    Tool::Arrow,
                    Tool::Rectangle,
                    Tool::Ellipse,
                    Tool::Pen,
                    Tool::Highlighter,
                    Tool::Text,
                ]
                .map(tool)
                .into(),
                [
                    Tool::Step,
                    Tool::Callout,
                    Tool::Redact,
                    Tool::Spotlight,
                    Tool::Magnifier,
                ]
                .map(tool)
                .into(),
            ],
            more: dock::More {
                key: DockKey::MoreTools,
                items: [Tool::Line, Tool::Measure, Tool::Eyedropper]
                    .map(tool)
                    .into(),
                open: open == Some(DockKey::MoreTools),
            },
            history,
            options: options.then(|| self.dock_options(open)).flatten(),
            deliver: None,
        }
    }

    /// The dock on the overlay, before what it adds of its own: no Crop, whose place the
    /// selection has, and no colour pick.
    pub(crate) fn overlay_dock(&self, open: Option<DockKey>) -> dock::Spec<DockKey> {
        let mut spec = self.dock(true, open);
        let elsewhere = |item: &Item<DockKey>| {
            !matches!(
                item.key,
                Some(DockKey::Do(Command::Tool(Tool::Crop | Tool::Eyedropper)))
            )
        };
        for group in spec.tools.iter_mut().chain([&mut spec.more.items]) {
            group.retain(elsewhere);
        }
        if self.reading {
            for item in spec.tools.iter_mut().flatten() {
                item.on = false;
            }
        }
        spec
    }

    /// The options row of the dock, from the same groups the toolbar shows.
    fn dock_options(&self, open: Option<DockKey>) -> Option<dock::Options<DockKey>> {
        let shown = self.shown_tool()?;
        let mut groups = self.option_groups().into_iter();
        let colours = docked(groups.next()?.items);
        let mut widths = Vec::new();
        let mut choices = Vec::new();
        for group in groups {
            let mut items = group.items.into_iter();
            // The toolbar names a group with a caption before it; the dock's flyout with a name.
            let Some(Art::Caption(name)) = items.next().map(|item| item.art) else {
                continue;
            };
            let items = docked(items);
            if name == "Width" {
                widths = four(items, shown);
            } else {
                choices.push(dock::Choice { name, items });
            }
        }
        Some(dock::Options {
            name: self.options_caption().into(),
            colours,
            custom: Some(Item::icon(DockKey::Custom, glyph::PLUS, "Another colour")),
            widths,
            choices,
            arrange: if self.has_selection() {
                docked(self.selection_group(true).items)
            } else {
                Vec::new()
            },
            rest: DockKey::MoreOptions,
            open: open == Some(DockKey::MoreOptions),
        })
    }

    /// Duplicate, Back, Front and Delete, usable while an object is selected. The overlay has
    /// no keys for Back and Front (`[` and `]` are not on every layout's unshifted keys, and its
    /// hotkeys go by key, not by character), so their tips name none there.
    pub(crate) fn selection_group(&self, editor: bool) -> Group<Command> {
        let on = self.selected.is_some();
        let (back, front) = if editor {
            ("Send backward · [", "Bring forward · ]")
        } else {
            ("Send backward", "Bring forward")
        };
        Group::new(vec![
            Item::icon(Command::Duplicate, icons::DUPLICATE, "Duplicate · Ctrl+D").enabled(on),
            Item::icon(Command::Backward, icons::BACKWARD, back).enabled(on),
            Item::icon(Command::Forward, icons::FORWARD, front).enabled(on),
            Item::icon(Command::Delete, glyph::DELETE, "Delete · Del").enabled(on),
        ])
    }
}

/// The dock while the text mode is on: what to do with the text, then the way out.
pub(crate) fn text_dock(
    text: &crate::recognise::TextMode,
    open: Option<DockKey>,
) -> dock::Spec<DockKey> {
    let (left, right) = text.groups();
    let row = |groups: Vec<Group<Command>>| groups.into_iter().map(|group| docked(group.items));
    dock::Spec {
        tools: row(left).collect(),
        more: dock::More {
            key: DockKey::MoreTools,
            items: Vec::new(),
            open: open == Some(DockKey::MoreTools),
        },
        history: row(right).flatten().collect(),
        options: None,
        deliver: None,
    }
}

/// The colours a tool offers, `colour` chosen. One that is not among them stands last.
fn swatches(tool: Tool, colour: [u8; 3]) -> Vec<Item<Command>> {
    let mut row = COLOURS;
    if tool == Tool::Highlighter {
        row[1] = (YELLOW, "Yellow");
    }
    let own = !row.iter().any(|(c, _)| *c == colour);
    row.into_iter()
        .chain(own.then_some((colour, "This colour")))
        .map(|(c, name)| Item::swatch(Command::Colour(c), c, name).on(c == colour))
        .collect()
}

/// The toolbar's items as the dock's.
fn docked(items: impl IntoIterator<Item = Item<Command>>) -> Vec<Item<DockKey>> {
    let items = items.into_iter();
    items
        .map(|item| Item {
            key: item.key.map(DockKey::Do),
            art: item.art,
            tip: item.tip,
            on: item.on,
            enabled: item.enabled,
        })
        .collect()
}

/// The four widths the dock shows of all there are: the thin ones, or the broad ones for the
/// highlighter, moved along as far as shows the chosen one. They are drawn as four strokes
/// that tell apart, whatever they measure.
fn four(mut items: Vec<Item<DockKey>>, tool: Tool) -> Vec<Item<DockKey>> {
    const SHOWN: usize = 4;
    let last = items.len().saturating_sub(SHOWN);
    let mut from = if tool == Tool::Highlighter { last } else { 0 };
    if let Some(on) = items.iter().position(|item| item.on) {
        from = from.clamp((on + 1).saturating_sub(SHOWN), on.min(last));
    }
    items.drain(..from);
    items.truncate(SHOWN);
    for (item, w) in items.iter_mut().zip([2., 4., 6., 9.]) {
        item.art = Art::Weight(w);
    }
    items
}

/// Which of a tool's two options a pick sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    First,
    Second,
}

fn slot_value(style: Style, slot: Slot) -> usize {
    match slot {
        Slot::First => style.width,
        Slot::Second => style.font,
    }
}

/// Where a magnifier's loupe goes: beside the source on the right, or else on the left, below
/// or above, whichever first fits in the visible picture; failing all, kept inside it.
fn loupe_centre(from: Point, to: Point, zoom: f32, visible: Option<Frame>) -> Point {
    let (low, high) = sorted(from, to);
    // The same whole pixels the library enlarges.
    let w = (high[0].ceil() - low[0].floor()) * zoom;
    let h = (high[1].ceil() - low[1].floor()) * zoom;
    let (cx, cy) = ((low[0] + high[0]) / 2., (low[1] + high[1]) / 2.);
    let candidates = [
        [high[0] + 12. + w / 2., cy],
        [low[0] - 12. - w / 2., cy],
        [cx, high[1] + 12. + h / 2.],
        [cx, low[1] - 12. - h / 2.],
    ];
    let Some(visible) = visible else {
        return candidates[0];
    };
    candidates
        .into_iter()
        .find(|c| fits(*c, w, h, visible))
        .unwrap_or_else(|| inside(candidates[0], w, h, visible))
}

/// Whether a box of `w` by `h` centred on `centre` lies inside `visible`.
fn fits(centre: Point, w: f32, h: f32, (low, high): Frame) -> bool {
    centre[0] - w / 2. >= low[0]
        && centre[0] + w / 2. <= high[0]
        && centre[1] - h / 2. >= low[1]
        && centre[1] + h / 2. <= high[1]
}

/// The nearest centre that keeps such a box inside `visible`, or centred on it when the box is
/// larger.
fn inside(centre: Point, w: f32, h: f32, (low, high): Frame) -> Point {
    let axis = |c: f32, size: f32, a: f32, b: f32| {
        if size >= b - a {
            (a + b) / 2.
        } else {
            c.clamp(a + size / 2., b - size / 2.)
        }
    };
    [
        axis(centre[0], w, low[0], high[0]),
        axis(centre[1], h, low[1], high[1]),
    ]
}

/// The widest a callout's bubble grows before its text wraps: eighteen text sizes, or the
/// visible picture if that is narrower.
fn callout_width(size: f32, visible: Option<Frame>) -> f32 {
    let widest = size * 18.;
    visible.map_or(widest, |(low, high)| widest.min(high[0] - low[0]))
}

/// A callout placed by a click: the bubble sized to the text as it will be drawn, its tail
/// pointing at the click.
fn callout(point: Point, text: String, size: f32, visible: Option<Frame>) -> Geometry {
    let [width, height] = annotations::callout_extent(&text, size, callout_width(size, visible));
    // Up and right of the click; on each axis the other way when that side does not fit, and
    // kept inside the picture when neither does. The tail always points back at the click.
    let (dx, dy) = (size + width / 2., size * 1.5 + height / 2.);
    let centre = match visible {
        Some((low, high)) => {
            let axis = |c: f32, d: f32, half: f32, a: f32, b: f32| {
                [c + d, c - d]
                    .into_iter()
                    .find(|m| m - half >= a && m + half <= b)
                    .unwrap_or_else(|| {
                        if 2. * half >= b - a {
                            (a + b) / 2.
                        } else {
                            (c + d).clamp(a + half, b - half)
                        }
                    })
            };
            [
                axis(point[0], dx, width / 2., low[0], high[0]),
                axis(point[1], -dy, height / 2., low[1], high[1]),
            ]
        }
        None => [point[0] + dx, point[1] - dy],
    };
    let from = [centre[0] - width / 2., centre[1] - height / 2.];
    Geometry::Callout {
        from,
        to: [from[0] + width, from[1] + height],
        tip: point,
        text,
        size,
    }
}

/// Sizes a callout's bubble to its text again after the text or its size changed, keeping
/// its top-left corner where it fits and moving it back inside the picture where it does not.
fn refit(shape: &mut Geometry, visible: Option<Frame>) {
    let Geometry::Callout {
        from,
        to,
        text,
        size,
        ..
    } = shape
    else {
        return;
    };
    let [width, height] = annotations::callout_extent(text, *size, callout_width(*size, visible));
    let (mut low, _) = sorted(*from, *to);
    if let Some((a, b)) = visible {
        for axis in 0..2 {
            let span = [width, height][axis];
            low[axis] = low[axis].min(b[axis] - span).max(a[axis]);
        }
    }
    *from = low;
    *to = [low[0] + width, low[1] + height];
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
    fn stepping_back_lets_go_of_the_object_then_of_the_tool_and_changes_no_edit() {
        let mut edit = Session::new(Document::default());
        assert!(!edit.step_back());
        edit.command(Command::Tool(Tool::Rectangle));
        edit.press([4., 4.], 6.);
        edit.moved([30., 22.], false);
        edit.release();
        let drawn = edit.document.clone();
        assert!(edit.handle().is_some());
        assert!(edit.step_back());
        assert!(edit.handle().is_none() && edit.tool == Tool::Rectangle);
        assert!(edit.step_back());
        assert!(edit.tool == Tool::Select);
        assert!(!edit.step_back());
        assert_eq!(edit.document, drawn);
    }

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
        assert_eq!(edit.colour, BLACK);
        edit.press([10., 10.], 6.);
        edit.release();
        assert!(edit.document.objects.is_empty());
        assert!(edit.command_labels().contains(&"Solid".to_string()));
        edit.press([10., 10.], 6.);
        edit.moved([50., 30.], false);
        edit.release();
        edit.cycle(Slot::First);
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
        // Longer text and a larger size refit the bubble from its corner.
        edit.edit_text([(from[0] + to[0]) / 2., (from[1] + to[1]) / 2.], 6., |_| {
            Some("Then here, and a good deal more text than fits on one line".into())
        });
        let Geometry::Callout {
            from: longer_from,
            to: longer_to,
            ..
        } = edit.document.objects[4].shape.clone()
        else {
            panic!("no callout");
        };
        assert_eq!(longer_from, from);
        assert!(longer_to[0] > to[0] && longer_to[1] > to[1]);
        let before = edit.document.objects[4].shape.clone();
        edit.cycle(Slot::Second);
        let Geometry::Callout {
            from: sized_from,
            to: sized_to,
            size: sized,
            ..
        } = edit.document.objects[4].shape.clone()
        else {
            panic!("no callout");
        };
        let Geometry::Callout {
            to: old_to,
            size: old_size,
            ..
        } = before
        else {
            unreachable!()
        };
        assert_ne!(sized, old_size);
        assert_eq!(sized_from, from);
        assert_ne!(sized_to, old_to);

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
        edit.cycle(Slot::First);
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
        edit.cycle(Slot::First);
        edit.press([400., 400.], 6.);
        edit.moved([460., 440.], false);
        edit.release();
        edit.command(Command::Tool(Tool::Measure));
        edit.cycle(Slot::Second);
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

    #[test]
    fn a_selected_object_shows_and_changes_only_its_own_options() {
        let mut edit = Session::new(Document::default());
        edit.command(Command::Tool(Tool::Spotlight));
        edit.press([10., 10.], 6.);
        edit.moved([60., 40.], false);
        edit.release();
        // Picking the tool again leaves the new spotlight; the options then set the next one.
        edit.command(Command::Tool(Tool::Spotlight));
        edit.cycle(Slot::First);
        edit.cycle(Slot::Second);
        edit.press([100., 100.], 6.);
        edit.moved([150., 140.], false);
        edit.release();
        edit.command(Command::Tool(Tool::Select));
        // On its edge: a spotlight is picked by its outline.
        edit.press([10., 25.], 6.);
        edit.release();
        assert_eq!(edit.selected, Some(0));
        let labels = edit.command_labels();
        assert!(labels.contains(&"Rect".to_string()), "{labels:?}");
        assert!(labels.contains(&"Dim 60%".to_string()), "{labels:?}");
        edit.cycle(Slot::Second);
        assert!(matches!(
            edit.document.objects[0].shape,
            Geometry::Spotlight {
                oval: false,
                dim: 75.,
                ..
            }
        ));
        assert!(matches!(
            edit.document.objects[1].shape,
            Geometry::Spotlight {
                oval: true,
                dim: 75.,
                ..
            }
        ));
    }

    #[test]
    fn the_loupe_and_the_bubble_stay_in_the_picture() {
        let mut edit = Session::new(Document::default());
        edit.picture = Some([200., 200.]);
        edit.command(Command::Tool(Tool::Magnifier));
        edit.press([100., 100.], 6.);
        edit.moved([160., 110.], false);
        edit.release();
        // Neither right nor left fits; below does.
        assert!(matches!(
            edit.document.objects[0].shape,
            Geometry::Magnifier {
                at: [130., 132.],
                ..
            }
        ));
        edit.command(Command::Tool(Tool::Callout));
        edit.edit_text([20., 8.], 6., |_| Some("Top corner".into()));
        let Geometry::Callout { from, to, tip, .. } = edit.document.objects[1].shape.clone() else {
            panic!("no callout");
        };
        assert_eq!(tip, [20., 8.]);
        assert!(from[0] >= 0. && from[1] >= 0. && to[0] <= 200. && to[1] <= 200.);
        assert!(from[1] > tip[1], "the bubble goes below a click at the top");
        // A crop narrows what shows.
        edit.document.crop = Some(Crop {
            x: 0,
            y: 0,
            width: 120,
            height: 200,
        });
        edit.command(Command::Tool(Tool::Magnifier));
        edit.press([50., 10.], 6.);
        edit.moved([80., 30.], false);
        edit.release();
        // The right side would fit the picture but not the crop, and the left neither.
        assert!(matches!(
            edit.document.objects[2].shape,
            Geometry::Magnifier { at: [65., 62.], .. }
        ));
    }

    #[test]
    fn a_frame_dragged_along_one_axis_draws_nothing() {
        let mut edit = Session::new(Document::default());
        edit.command(Command::Tool(Tool::Redact));
        edit.press([10., 10.], 6.);
        edit.moved([80., 10.], false);
        edit.release();
        assert!(edit.document.objects.is_empty());
        edit.command(Command::Tool(Tool::Measure));
        edit.press([10., 10.], 6.);
        edit.moved([80., 10.], false);
        edit.release();
        assert_eq!(edit.document.objects.len(), 1);
    }

    #[test]
    fn a_click_with_a_tool_that_is_dragged_draws_nothing_and_is_no_step_to_undo() {
        for tool in [
            Tool::Arrow,
            Tool::Line,
            Tool::Rectangle,
            Tool::Ellipse,
            Tool::Redact,
            Tool::Spotlight,
            Tool::Magnifier,
            Tool::Measure,
        ] {
            let mut edit = Session::new(Document::default());
            edit.command(Command::Tool(tool));
            edit.press([10., 10.], 6.);
            edit.moved([10., 11.], false);
            edit.release();
            assert!(edit.document.objects.is_empty(), "{tool:?}");
            assert!(edit.undo.is_empty() && !edit.has_selection(), "{tool:?}");
        }
    }

    #[test]
    fn a_line_has_a_handle_at_each_end_and_a_frame_at_each_corner() {
        let mut edit = Session::new(Document::default());
        edit.command(Command::Tool(Tool::Arrow));
        edit.press([10., 40.], 6.);
        edit.moved([80., 20.], false);
        edit.release();
        assert_eq!(edit.handles().len(), 2);
        // The start is pulled away; the head stays.
        edit.press([10., 40.], 6.);
        edit.moved([15., 60.], false);
        edit.release();
        assert_eq!(edit.document.objects.len(), 1);
        assert!(matches!(
            edit.document.objects[0].shape,
            Geometry::Arrow {
                from: [15., 60.],
                to: [80., 20.],
                ..
            }
        ));
        edit.command(Command::Tool(Tool::Rectangle));
        edit.press([100., 100.], 6.);
        edit.moved([160., 150.], false);
        edit.release();
        assert_eq!(edit.handles().len(), 4);
        // Its top left corner is pulled in; the bottom right one stays.
        edit.press([100., 100.], 6.);
        edit.moved([120., 110.], false);
        edit.release();
        let bounds = edit.document.objects[1].shape.bounds();
        assert_eq!(bounds, ([120., 110.], [160., 150.]));
    }

    #[test]
    fn the_frame_of_a_stroke_goes_round_its_ink() {
        let mut edit = Session::new(Document::default());
        edit.command(Command::Tool(Tool::Highlighter));
        edit.press([20., 30.], 6.);
        edit.moved([80., 30.], false);
        edit.release();
        let (low, high) = edit.outline().unwrap();
        assert!(high[1] - low[1] > 4., "{low:?} {high:?}");
        assert!(low[0] < 20. && high[0] > 80.);
    }

    #[test]
    fn a_moved_loupe_stays_in_the_picture_and_a_copied_step_counts_on() {
        let mut edit = Session::new(Document::default());
        edit.picture = Some([200., 200.]);
        edit.command(Command::Tool(Tool::Magnifier));
        edit.press([20., 80.], 6.);
        edit.moved([40., 100.], false);
        edit.release();
        edit.command(Command::Tool(Tool::Select));
        // A magnifier is picked by its source's frame or its loupe.
        edit.press([20., 90.], 6.);
        edit.moved([140., 90.], false);
        edit.release();
        let Geometry::Magnifier { from, to, at, zoom } = edit.document.objects[0].shape else {
            panic!("no magnifier");
        };
        assert_eq!(from, [140., 80.], "the magnifier moved");
        let w = (to[0] - from[0]) * zoom;
        let h = (to[1] - from[1]) * zoom;
        assert!(
            fits(at, w, h, ([0., 0.], [200., 200.])),
            "the loupe at {at:?} left the picture"
        );

        edit.command(Command::Tool(Tool::Step));
        edit.press([60., 160.], 6.);
        edit.release();
        edit.command(Command::Duplicate);
        let numbers: Vec<_> = edit
            .document
            .objects
            .iter()
            .filter_map(|o| match o.shape {
                Geometry::Step { number, .. } => Some(number),
                _ => None,
            })
            .collect();
        assert_eq!(numbers, [1, 2]);
    }
}
