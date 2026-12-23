//! The pieces drawn over a frozen screenshot. The caller owns input, placement on displays,
//! and the clock. Deliberately not here: native windows, selection geometry, or the clipboard.

#![forbid(unsafe_code)]

pub mod dock;
pub mod icons;
pub mod look;
pub mod marks;
mod pill;
pub mod toolbar;

use mdcap_model::{
    geom::{Pt, Rect},
    overlay::{LOUPE_SIDE, Rounded},
    picker::frame_rate_label,
    recording::{Codec, FrameRate, Options, Sound},
};
use mdshared_text::bitmap::Bitmap;
use mdshared_text::image::Image;
use mdshared_ui::{
    controls::{button, icon_button},
    glyph,
};
use mdshared_ui::{
    gfx::{Face, Gfx, Painter, Rect as BoxRect},
    theme::{DARK, LIGHT, Palette},
};

/// The commands available after selecting pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// Send the selection to the clipboard.
    Copy,
    /// Write a flat file.
    Save,
    /// End the capture.
    Close,
}

const BUTTONS: [Button; 3] = [Button::Copy, Button::Save, Button::Close];

impl Button {
    fn glyph(self) -> &'static str {
        match self {
            Self::Copy => glyph::COPY,
            Self::Save => glyph::SAVE,
            Self::Close => glyph::CLOSE,
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Self::Copy => "Copy  ·  Enter or Ctrl+C",
            Self::Save => "Save  ·  Ctrl+S",
            Self::Close => "Close  ·  Esc",
        }
    }
}

/// The width of the overlay's annotation toolbar, delivery buttons included, in logical px.
pub const OVERLAY_W: f32 = 800.;
/// The height of a toolbar tip, in logical px.
pub const TIP_H: f32 = 24.;

/// The placement of the toolbar in device pixels. No state is held between calls.
#[derive(Clone, Copy, Debug)]
pub struct Bar {
    rect: Rect,
    slots: [Rect; 3],
}

impl Bar {
    /// Lays the toolbar below the selection, or above it when there is less space below.
    pub fn place(bounds: Rect, selected: Rect, dpi: u32) -> Option<Self> {
        if bounds.w < 3 || bounds.h < 3 || selected.is_empty() {
            return None;
        }
        let scale = scale(dpi);
        let w = ((114.0 * scale).round() as i32).min(bounds.w);
        let h = ((38.0 * scale).round() as i32).min(bounds.h);
        let mut y = selected.bottom().saturating_add(8);
        if y.saturating_add(h) > bounds.bottom() {
            y = selected.y.saturating_sub(h).saturating_sub(8);
            if y < bounds.y {
                y = selected.bottom().saturating_sub(h);
            }
        }
        let rect = Rect::new(selected.x, y, w, h).clamp_into(bounds);
        Some(Self::at(rect))
    }

    fn at(rect: Rect) -> Self {
        let Rect { w, h, .. } = rect;
        let slots = [0, 1, 2].map(|i| {
            let x = w * i / 3;
            Rect::new(rect.x + x, rect.y, w * (i + 1) / 3 - x, h)
        });
        Self { rect, slots }
    }

    /// Places the annotation toolbar and the delivery buttons as one group of two rows: the
    /// options row on top and the tools row under it, which ends with the delivery buttons.
    /// Below the selection when it fits, else above it, else inside its bottom edge. Answers
    /// the delivery buttons, the options row and the part of the tools row left of them, in
    /// device pixels.
    pub fn with_rows(bounds: Rect, selected: Rect, dpi: u32) -> Option<(Self, Rect, Rect)> {
        let scale = scale(dpi);
        let action = (114. * scale).round() as i32;
        let gap = (6. * scale).round() as i32;
        let row = (toolbar::ROW * scale).round() as i32;
        let w = ((OVERLAY_W * scale).round() as i32).min(bounds.w);
        let h = 2 * row + gap;
        if w <= action + gap || h > bounds.h || selected.is_empty() {
            return None;
        }
        let below = selected.bottom().saturating_add(8);
        let above = selected.y.saturating_sub(h + 8);
        let y = if below.saturating_add(h) <= bounds.bottom() {
            below
        } else if above >= bounds.y {
            above
        } else {
            selected.bottom().saturating_sub(h)
        };
        let group = Rect::new(selected.x, y, w, h).clamp_into(bounds);
        let options = Rect::new(group.x, group.y, group.w, row);
        let tools_y = group.y + row + gap;
        let buttons = Self::at(Rect::new(group.right() - action, tools_y, action, row));
        let tools = Rect::new(group.x, tools_y, group.w - action - gap, row);
        Some((buttons, options, tools))
    }

    /// Where the delivery buttons are, in device pixels.
    pub fn rect(self) -> Rect {
        self.rect
    }

    /// Finds the button at a device-pixel location, or none outside the bar.
    pub fn hit(self, at: Pt) -> Option<Button> {
        self.slots
            .iter()
            .position(|slot| slot.contains(at))
            .map(|i| BUTTONS[i])
    }
}

/// One control of the recording picker's options bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cell {
    /// Sound: `false` is off, `true` the system mix.
    Sound(bool),
    ApplicationSound,
    /// A frame-rate choice.
    Rate(FrameRate),
    /// The pointer in the recording, on or off.
    Pointer,
    /// The 3-2-1 countdown, on or off.
    Countdown,
    /// The video codec: shows the chosen one, and a press takes the next.
    Codec,
    /// Keep HDR, on or off.
    Hdr,
    /// Start recording.
    Record,
}

impl Cell {
    /// `compact` shortens the sound labels for a display the whole bar does not fit.
    fn label(self, options: &Options, compact: bool) -> &'static str {
        match self {
            Self::Sound(false) => "No sound",
            Self::ApplicationSound if compact => "App",
            Self::ApplicationSound => "One application",
            Self::Sound(true) if compact => "System",
            Self::Sound(true) => "System sound",
            Self::Rate(rate) => frame_rate_label(rate),
            Self::Pointer => "Pointer",
            Self::Countdown => "3-2-1",
            Self::Codec => options.codec.name(),
            Self::Hdr => "HDR",
            Self::Record => "Record",
        }
    }

    /// The width in logical pixels.
    fn width(self, compact: bool) -> f32 {
        match self {
            Self::Sound(false) => 70.0,
            Self::Sound(true) if compact => 60.0,
            Self::ApplicationSound if compact => 44.0,
            Self::Sound(true) => 92.0,
            Self::ApplicationSound => 120.0,
            Self::Rate(FrameRate::Display) => 64.0,
            Self::Rate(FrameRate::Fps120) => 44.0,
            Self::Rate(_) => 36.0,
            Self::Pointer => 66.0,
            Self::Countdown => 56.0,
            Self::Codec => 54.0,
            Self::Hdr => 44.0,
            Self::Record => 84.0,
        }
    }

    fn on(self, options: &Options) -> bool {
        match self {
            Self::Sound(system) => options.sound == if system { Sound::System } else { Sound::Off },
            Self::ApplicationSound => matches!(
                options.sound,
                Sound::Application(_) | Sound::RegionApplication
            ),
            Self::Rate(rate) => options.frame_rate == rate,
            Self::Pointer => options.cursor,
            Self::Countdown => options.countdown,
            // Lit when it is not the default, so an unusual file format is seen before Record.
            Self::Codec => options.codec != Codec::H264,
            Self::Hdr => options.keep_hdr,
            Self::Record => false,
        }
    }
}

const CELLS: [Cell; 12] = [
    Cell::Sound(false),
    Cell::Sound(true),
    Cell::ApplicationSound,
    Cell::Rate(FrameRate::Fps30),
    Cell::Rate(FrameRate::Fps60),
    Cell::Rate(FrameRate::Fps120),
    Cell::Rate(FrameRate::Display),
    Cell::Pointer,
    Cell::Countdown,
    Cell::Codec,
    Cell::Hdr,
    Cell::Record,
];
/// A gap precedes the cell at each of these indices.
const GAPS: [usize; 4] = [3, 7, 9, 11];
const RECORD_RED: mdshared_ui::gfx::Rgb = mdshared_ui::gfx::rgb(0xe5484d);

/// The placement of the recording picker's options bar in device pixels.
#[derive(Clone, Debug)]
pub struct RecordBar {
    rect: Rect,
    cells: Vec<(Cell, Rect)>,
    compact: bool,
    hdr: bool,
}

impl RecordBar {
    /// Lays the bar below the selection, or above it, or inside its lower edge, with shorter
    /// labels where the display is too narrow for the full ones. `None` when it is too small
    /// for those too; the keys still work then.
    pub fn place(bounds: Rect, selected: Rect, dpi: u32) -> Option<Self> {
        if selected.is_empty() {
            return None;
        }
        let s = scale(dpi);
        let (pad, gap) = (6.0, 10.0);
        let width = |compact: bool| {
            let cells = CELLS.iter().map(|c| c.width(compact)).sum::<f32>();
            ((cells + GAPS.len() as f32 * gap + 2.0 * pad) * s).round() as i32
        };
        let compact = width(false) > bounds.w;
        let w = width(compact);
        let h = (40.0 * s).round() as i32;
        if w > bounds.w || h > bounds.h {
            return None;
        }
        let mut y = selected.bottom().saturating_add(8);
        if y.saturating_add(h) > bounds.bottom() {
            y = selected.y.saturating_sub(h).saturating_sub(8);
            if y < bounds.y {
                y = selected.bottom().saturating_sub(h + 8);
            }
        }
        let rect = Rect::new(selected.x, y, w, h).clamp_into(bounds);
        let mut x = pad * s;
        let mut cells = Vec::new();
        for (i, cell) in CELLS.into_iter().enumerate() {
            if GAPS.contains(&i) {
                x += gap * s;
            }
            let cw = cell.width(compact) * s;
            let left = rect.x + x.round() as i32;
            let right = rect.x + (x + cw).round() as i32;
            cells.push((cell, Rect::new(left, rect.y, right - left, h)));
            x += cw;
        }
        Some(Self {
            rect,
            cells,
            compact,
            hdr: false,
        })
    }

    /// Whether Keep HDR can be chosen for what is selected; it is drawn faint otherwise.
    pub fn with_hdr(mut self, offered: bool) -> Self {
        self.hdr = offered;
        self
    }

    /// The control at a device-pixel location.
    pub fn hit(&self, at: Pt) -> Option<Cell> {
        self.cells
            .iter()
            .find(|(_, r)| r.contains(at))
            .map(|(c, _)| *c)
    }

    /// The bar's rectangle.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// The rectangle of one control.
    pub fn cell_rect(&self, cell: Cell) -> Option<Rect> {
        self.cells.iter().find(|(c, _)| *c == cell).map(|(_, r)| *r)
    }
}

/// Aiming details for one display, in device pixels. Only drawing reads these values.
pub struct Look<'a> {
    /// Physical display rectangle.
    pub bounds: Rect,
    /// Display DPI, used for control sizing.
    pub dpi: u32,
    /// Mouse position on the virtual desktop.
    pub pointer: Pt,
    /// The selected rectangle, if any.
    pub selected: Option<Rect>,
    /// The window under the mouse while no selection exists.
    pub proposed: Option<Rect>,
    /// Rounded window silhouette when outlining a window capture.
    pub rounded: Option<Rounded>,
    /// The rectangle of the toolbar if this display owns it.
    pub bar: Option<Bar>,
    /// The button currently pressed.
    pub pressed: Option<Button>,
    /// Whether this display owns the selection size label.
    pub size_label: bool,
    /// Hides aiming furniture while the desktop is live.
    pub frame_only: bool,
    /// Brief explanation of an unavailable shortcut.
    pub hint: Option<&'a str>,
    /// The size currently being typed.
    pub size: &'a str,
}

/// A small premultiplied BGRA image ready for a layered window.
pub struct Sprite {
    /// Where the image appears, in device pixels.
    pub rect: Rect,
    /// Top-down bytes for the rectangle.
    pub bgra: Vec<u8>,
}

/// Presentation state for the recording control bar.
pub struct RecordingControls<'a> {
    pub sound_level: Option<u8>,
    pub text: &'a str,
    pub short_text: &'a str,
    pub minimal_text: &'a str,
    pub confirm: bool,
    pub pause_label: Option<&'static str>,
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
}

fn fitting_status<'a>(
    full: &'a str,
    short: &'a str,
    minimal: &'a str,
    width: f32,
    mut measure: impl FnMut(&str) -> f32,
) -> &'a str {
    if measure(full) <= width {
        full
    } else if measure(short) <= width {
        short
    } else {
        minimal
    }
}

/// Logical size and button bounds shared by the painter and the window's hit testing.
pub fn recording_controls_height(width: i32) -> i32 {
    if width < 360 { 176 } else { 44 }
}
pub fn recording_control_buttons(width: i32, height: i32) -> [Rect; 3] {
    if width < 360 {
        [
            Rect::new(4, 48, width - 8, 36),
            Rect::new(4, 92, width - 8, 36),
            if height >= 176 {
                Rect::new(4, 136, width - 8, 36)
            } else {
                Rect::new(0, 0, 0, 0)
            },
        ]
    } else {
        let left = width - 200;
        [
            Rect::new(left, 4, 80, height - 8),
            Rect::new(left + 85, 4, 110, height - 8),
            Rect::new(left - 85, 4, 80, height - 8),
        ]
    }
}

/// Device-pixel button rectangles, using the same rounded edges as the painter.
pub fn recording_control_buttons_px(width: i32, height: i32, dpi: u32) -> [Rect; 3] {
    let s = scale(dpi);
    let logical = recording_control_buttons(
        (width as f32 / s) as i32,
        (height as f32 / s).round() as i32,
    );
    logical.map(|r| {
        let x = (r.x as f32 * s).round() as i32;
        let y = (r.y as f32 * s).round() as i32;
        let right = ((r.x + r.w) as f32 * s).round() as i32;
        let bottom = ((r.y + r.h) as f32 * s).round() as i32;
        Rect::new(x, y, right - x, bottom - y)
    })
}

// The recorder's clock and durable progress produce new text layouts throughout a take.
// Reuse layouts across nearby repaints, then release them before old status text accumulates.
const RECORDING_CONTROL_CACHE_PAINTS: u8 = 16;

/// The toolkit font and glyph caches for one capture. Create after the first frozen frame.
pub struct Draw {
    gfx: Gfx,
    palette: Palette,
    recording_control_paints: u8,
}

impl Draw {
    /// Draw the recorder's small control bar with transparent rounded corners.
    pub fn recording_controls(
        &mut self,
        rect: Rect,
        dpi: u32,
        state: &RecordingControls<'_>,
    ) -> Option<Sprite> {
        if self.recording_control_paints == RECORDING_CONTROL_CACHE_PAINTS {
            self.gfx.release_caches();
            self.recording_control_paints = 0;
        }
        self.recording_control_paints += 1;
        let mut sprites = Vec::new();
        self.piece(
            &mut sprites,
            rect,
            rect,
            dpi,
            Art::RecordingControls(state, dpi, rect.w, rect.h),
        );
        sprites.pop()
    }

    /// Draw one dashed edge of the recording frame.
    pub fn recording_edge(&mut self, rect: Rect, dpi: u32, horizontal: bool) -> Option<Sprite> {
        let mut sprites = Vec::new();
        self.piece(
            &mut sprites,
            rect,
            rect,
            dpi,
            Art::RecordingEdge(horizontal),
        );
        sprites.pop()
    }
    /// Starts a renderer using the requested light or dark toolkit palette.
    pub fn new(dark: bool) -> Self {
        Self {
            gfx: Gfx::new(),
            palette: if dark { DARK } else { LIGHT },
            recording_control_paints: 0,
        }
    }

    /// Starts a renderer for the recording picker: the aiming furniture is drawn in red.
    pub fn recording(dark: bool) -> Self {
        let mut draw = Self::new(dark);
        draw.palette.accent = RECORD_RED;
        draw
    }

    /// Paints the recording picker's options bar.
    pub fn record_bar(
        &mut self,
        bounds: Rect,
        dpi: u32,
        bar: &RecordBar,
        options: &Options,
        hover: Option<Cell>,
        pressed: Option<Cell>,
    ) -> Option<Sprite> {
        let state = BarState {
            bar,
            options,
            hover,
            pressed,
        };
        let mut images = Vec::new();
        self.piece(&mut images, bounds, bar.rect, dpi, Art::RecordBar(&state));
        images.pop()
    }

    /// Paints the countdown digit centred on a point.
    pub fn countdown(&mut self, bounds: Rect, dpi: u32, centre: Pt, digit: u32) -> Option<Sprite> {
        let side = (96.0 * scale(dpi)).round() as i32;
        let rect =
            Rect::new(centre.x - side / 2, centre.y - side / 2, side, side).clamp_into(bounds);
        let mut images = Vec::new();
        self.piece(&mut images, bounds, rect, dpi, Art::Countdown(digit));
        images.pop()
    }

    /// Paints the crosshair, label, outline, handles, and toolbar pieces that intersect the display.
    pub fn aim(&mut self, look: &Look<'_>) -> Vec<Sprite> {
        self.aim_pieces(look, None)
    }

    /// Outlines the screen pieces of a repeated capture, with handles on the output canvas.
    pub fn aim_pieces(&mut self, look: &Look<'_>, pieces: Option<&[Rect]>) -> Vec<Sprite> {
        let mut images = Vec::new();
        if look.bounds.is_empty() {
            return images;
        }
        let hover = look.bar.and_then(|bar| bar.hit(look.pointer));
        if !look.frame_only && look.bounds.contains(look.pointer) && hover.is_none() {
            self.piece(
                &mut images,
                look.bounds,
                Rect::new(look.pointer.x, look.bounds.y, 2, look.bounds.h),
                look.dpi,
                Art::Cross(true),
            );
            self.piece(
                &mut images,
                look.bounds,
                Rect::new(look.bounds.x, look.pointer.y, look.bounds.w, 2),
                look.dpi,
                Art::Cross(false),
            );
            let position = format!("{}, {}", look.pointer.x, look.pointer.y);
            let label = if look.size.is_empty() {
                &position
            } else {
                look.size
            };
            let rect = label_rect(look.bounds, look.pointer, look.dpi, false);
            self.piece(&mut images, look.bounds, rect, look.dpi, Art::Label(label));
        }
        if let Some(rect) = look
            .selected
            .or(look.proposed)
            .filter(|r| !r.is_empty() && r.intersect(look.bounds).is_some())
        {
            if let Some(round) = look.rounded {
                let frame = round.frame;
                let radius = round.radius.clamp(0, frame.w.min(frame.h).max(0) / 2);
                for edge in outline_edges(frame, radius) {
                    self.piece(&mut images, look.bounds, edge, look.dpi, Art::Outline);
                }
                for x in [frame.x, frame.right() - radius] {
                    for y in [frame.y, frame.bottom() - radius] {
                        let corner = Rect::new(x, y, radius, radius);
                        self.piece(
                            &mut images,
                            look.bounds,
                            corner,
                            look.dpi,
                            Art::Corner(round, corner),
                        );
                    }
                }
            } else {
                for &part in pieces.unwrap_or(std::slice::from_ref(&rect)) {
                    for edge in outline_edges(part, 0) {
                        self.piece(&mut images, look.bounds, edge, look.dpi, Art::Outline);
                    }
                }
            }
            if look.selected.is_some() && !look.frame_only {
                let side = (8.0 * scale(look.dpi)).round() as i32;
                for (row, y) in [rect.y, rect.y + rect.h / 2, rect.bottom()]
                    .into_iter()
                    .enumerate()
                {
                    for (col, x) in [rect.x, rect.x + rect.w / 2, rect.right()]
                        .into_iter()
                        .enumerate()
                    {
                        if (row, col) != (1, 1) {
                            self.piece(
                                &mut images,
                                look.bounds,
                                Rect::new(x - side / 2, y - side / 2, side, side),
                                look.dpi,
                                Art::Handle,
                            );
                        }
                    }
                }
            }
            if look.size_label {
                let label = format!("{} × {}", rect.w, rect.h);
                self.piece(
                    &mut images,
                    look.bounds,
                    label_rect(look.bounds, Pt::new(rect.x, rect.y), look.dpi, true),
                    look.dpi,
                    Art::Label(&label),
                );
            }
        }
        if let Some(bar) = look.bar {
            self.piece(
                &mut images,
                look.bounds,
                bar.rect,
                look.dpi,
                Art::Toolbar(hover, look.pressed),
            );
            if let Some(button) = hover {
                // The buttons sit on the panel's lower row (`Bar::with_rows`); the tip goes
                // above the options row, where the tools' tips are, not over its controls.
                let options_gap = bar.rect.h + (6.0 * scale(look.dpi)).round() as i32;
                let rect = label_rect(
                    look.bounds,
                    Pt::new(look.pointer.x, bar.rect.y.saturating_sub(options_gap)),
                    look.dpi,
                    true,
                );
                self.piece(
                    &mut images,
                    look.bounds,
                    rect,
                    look.dpi,
                    Art::Label(button.hint()),
                );
            }
        }
        if let Some(hint) = look.hint.filter(|_| look.bounds.contains(look.pointer)) {
            let rect = label_rect(look.bounds, look.pointer, look.dpi, true);
            self.piece(&mut images, look.bounds, rect, look.dpi, Art::Label(hint));
        }
        images
    }

    /// Paints a small confirmation pill beside the pointer. The caller applies the fade opacity.
    pub fn notice(&mut self, bounds: Rect, pointer: Pt, dpi: u32, message: &str) -> Option<Sprite> {
        if message.is_empty() {
            return None;
        }
        let mut images = Vec::new();
        self.piece(
            &mut images,
            bounds,
            label_rect(bounds, pointer, dpi, false),
            dpi,
            Art::Notice(message),
        );
        images.pop()
    }

    /// Draws the pixel grid, centre colour and coordinates beside the pointer.
    pub fn loupe(
        &mut self,
        bounds: Rect,
        pointer: Pt,
        dpi: u32,
        pixels: &[u32; 121],
    ) -> Option<Sprite> {
        let rect = loupe_rect(bounds, pointer, dpi)?;
        let mut pieces = Vec::new();
        self.piece(&mut pieces, bounds, rect, dpi, Art::Loupe(pointer, pixels));
        pieces.pop()
    }

    /// Draws a quiet capture thumbnail at the lower right of the work area.
    pub fn thumbnail(&mut self, bounds: Rect, dpi: u32, picture: &Image) -> Option<Sprite> {
        if bounds.is_empty() {
            return None;
        }
        let s = scale(dpi);
        let w = ((204.0 * s).round() as i32).min(bounds.w);
        let h = ((138.0 * s).round() as i32).min(bounds.h);
        let margin = (14.0 * s).round() as i32;
        let rect = Rect::new(
            bounds.right() - w - margin,
            bounds.bottom() - h - margin,
            w,
            h,
        )
        .clamp_into(bounds);
        let mut pieces = Vec::new();
        self.piece(&mut pieces, bounds, rect, dpi, Art::Thumbnail(picture));
        pieces.pop()
    }

    /// Paints an opaque annotation control onto the overlay's native sprite surface.
    pub fn annotation_sprite(
        &mut self,
        rect: Rect,
        dpi: u32,
        paint: impl FnOnce(&mut Painter<'_>, &Palette, BoxRect),
    ) -> Sprite {
        let scale = scale(dpi);
        let mut bitmap = Bitmap::new(rect.w as u32, rect.h as u32);
        bitmap.clear(self.palette.bar);
        let mut painter = Painter::new(&mut bitmap, &mut self.gfx, scale);
        paint(
            &mut painter,
            &self.palette,
            BoxRect::new(0., 0., rect.w as f32 / scale, rect.h as f32 / scale),
        );
        Sprite {
            rect,
            bgra: bitmap.pixels,
        }
    }

    /// Paints a toolbar row of the annotation panel in a popup frame, with its rounded corners
    /// see-through, onto the overlay's sprite surface. `paint` gets the frame's rectangle in
    /// logical px.
    pub fn panel_row(
        &mut self,
        bounds: Rect,
        rect: Rect,
        dpi: u32,
        paint: impl Fn(&mut Painter<'_>, &Palette, BoxRect),
    ) -> Option<Sprite> {
        let mut out = Vec::new();
        self.paint_piece(&mut out, bounds, rect, dpi, |p, pal, r| {
            p.frame(r, 8.0, pal.popup, pal.popup_line);
            paint(p, pal, r);
        });
        out.pop()
    }

    /// A small plate of text, as wide as the text, whose left edge is at `x` and top at `y` (device
    /// px) and kept inside `bounds`: the toolbar's tips and notes. Its corners are see-through, so
    /// it covers no more of the capture than its words.
    pub fn tip(&mut self, bounds: Rect, x: i32, y: i32, text: &str, dpi: u32) -> Option<Sprite> {
        let scale = scale(dpi);
        let mut probe = Bitmap::new(1, 1);
        let width =
            Painter::new(&mut probe, &mut self.gfx, scale).measure(Face::Ui, 12., text) + 16.;
        let w = (width * scale).ceil() as i32;
        let h = (TIP_H * scale).round() as i32;
        let rect = Rect::new(x, y, w.min(bounds.w), h).clamp_into(bounds);
        let mut out = Vec::new();
        self.paint_piece(&mut out, bounds, rect, dpi, |p, pal, r| {
            p.frame(r, 6.0, pal.popup, pal.popup_line);
            p.text(Face::Ui, 12., r.x + 8., r.cy(), text, pal.text, r.w - 12.);
        });
        out.pop()
    }

    /// Paints anything onto a see-through sprite over `rect`, in device pixels, cut to `bounds`.
    /// `paint` gets the rectangle in its own logical pixels and is called more than once. For the
    /// [`dock`] and the [`marks`], whose shadows need the room their `bounds` ask for.
    pub fn sprite(
        &mut self,
        bounds: Rect,
        rect: Rect,
        dpi: u32,
        paint: impl Fn(&mut Painter<'_>, &Palette, BoxRect),
    ) -> Option<Sprite> {
        let mut out = Vec::new();
        self.paint_piece(&mut out, bounds, rect, dpi, paint);
        out.pop()
    }

    /// The width of some words, in logical pixels: what the layouts of [`dock`] and [`marks`]
    /// ask for.
    pub fn measure(&mut self, dpi: u32, face: Face, size: f32, words: &str) -> f32 {
        let mut probe = Bitmap::new(1, 1);
        Painter::new(&mut probe, &mut self.gfx, scale(dpi)).measure(face, size, words)
    }

    fn piece(&mut self, out: &mut Vec<Sprite>, bounds: Rect, rect: Rect, dpi: u32, art: Art<'_>) {
        self.paint_piece(out, bounds, rect, dpi, |p, pal, r| paint(p, pal, r, art));
    }

    fn paint_piece(
        &mut self,
        out: &mut Vec<Sprite>,
        bounds: Rect,
        rect: Rect,
        dpi: u32,
        draw: impl Fn(&mut Painter<'_>, &Palette, BoxRect),
    ) {
        let Some(visible) = rect.intersect(bounds) else {
            return;
        };
        let mut dark = Bitmap::new(visible.w as u32, visible.h as u32);
        let mut light = Bitmap::new(visible.w as u32, visible.h as u32);
        dark.clear([0; 3]);
        light.clear([255; 3]);
        let scale = scale(dpi);
        // Painter composites to an opaque bitmap. Drawing against black and white recovers
        // coverage at antialiased edges, keeping the RGB from black as premultiplied colour.
        for bmp in [&mut dark, &mut light] {
            let mut painter = Painter::new(bmp, &mut self.gfx, scale);
            let rect = BoxRect::new(
                (rect.x - visible.x) as f32 / scale,
                (rect.y - visible.y) as f32 / scale,
                rect.w as f32 / scale,
                rect.h as f32 / scale,
            );
            draw(&mut painter, &self.palette, rect);
        }
        for (dark, light) in dark
            .pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(light.pixels.as_chunks::<4>().0)
        {
            let uncovered = light[..3]
                .iter()
                .zip(&dark[..3])
                .map(|(&l, &d)| l.saturating_sub(d))
                .max()
                .unwrap_or(0);
            dark[3] = (255 - uncovered).max(dark[0]).max(dark[1]).max(dark[2]);
        }
        out.push(Sprite {
            rect: visible,
            bgra: dark.pixels,
        });
    }
}

fn scale(dpi: u32) -> f32 {
    dpi.clamp(48, 768) as f32 / 96.0
}

fn label_rect(bounds: Rect, point: Pt, dpi: u32, above: bool) -> Rect {
    let s = scale(dpi);
    let height = (26.0 * s) as i32;
    Rect::new(
        point.x.saturating_add(10),
        if above {
            point.y.saturating_sub(height + 5)
        } else {
            point.y.saturating_add(12)
        },
        ((174.0 * s) as i32).min(bounds.w),
        height.min(bounds.h),
    )
    .clamp_into(bounds)
}

fn loupe_rect(bounds: Rect, at: Pt, dpi: u32) -> Option<Rect> {
    let s = scale(dpi);
    let (w, h, gap) = (
        (158.0 * s).round() as i32,
        (194.0 * s).round() as i32,
        (24.0 * s).round() as i32,
    );
    if w > bounds.w || h > bounds.h || !bounds.contains(at) {
        return None;
    }
    let x = if at.x + gap + w <= bounds.right() {
        at.x + gap
    } else {
        at.x - gap - w
    };
    let y = if at.y + gap + h <= bounds.bottom() {
        at.y + gap
    } else {
        at.y - gap - h
    };
    let rect = Rect::new(x, y, w, h).clamp_into(bounds);
    (!rect.contains(at)).then_some(rect)
}

#[derive(Clone, Copy)]
enum Art<'a> {
    RecordingControls(&'a RecordingControls<'a>, u32, i32, i32),
    RecordingEdge(bool),
    Cross(bool),
    Outline,
    Corner(Rounded, Rect),
    Handle,
    Label(&'a str),
    Toolbar(Option<Button>, Option<Button>),
    Notice(&'a str),
    Loupe(Pt, &'a [u32; 121]),
    Thumbnail(&'a Image),
    RecordBar(&'a BarState<'a>),
    Countdown(u32),
}

struct BarState<'a> {
    bar: &'a RecordBar,
    options: &'a Options,
    hover: Option<Cell>,
    pressed: Option<Cell>,
}

fn outline_edges(frame: Rect, radius: i32) -> [Rect; 4] {
    let w = frame.w - 2 * radius;
    let h = frame.h - 2 * radius;
    [
        Rect::new(frame.x + radius, frame.y, w, 1),
        Rect::new(frame.x + radius, frame.bottom() - 1, w, 1),
        Rect::new(frame.x, frame.y + radius, 1, h),
        Rect::new(frame.right() - 1, frame.y + radius, 1, h),
    ]
}

fn paint(p: &mut Painter<'_>, pal: &Palette, r: BoxRect, art: Art<'_>) {
    match art {
        Art::RecordingEdge(horizontal) => {
            let length = if horizontal { r.w } else { r.h };
            let mut start = 0.0;
            while start < length {
                let len = 8.0_f32.min(length - start);
                p.fill(
                    if horizontal {
                        BoxRect::new(r.x + start, r.y, len, r.h)
                    } else {
                        BoxRect::new(r.x, r.y + start, r.w, len)
                    },
                    RECORD_RED,
                );
                start += 13.0;
            }
        }
        Art::RecordingControls(state, dpi, width, height) => {
            p.frame(r, 8.0, pal.popup, pal.popup_line);
            let left = (r.w
                - if state.confirm || state.pause_label.is_none() {
                    200.0
                } else {
                    285.0
                })
            .max(0.0);
            let compact = r.w < 360.0;
            let meter = !compact && !state.confirm && left > 330.0 && state.sound_level.is_some();
            let text_y = if compact { r.y + 22.0 } else { r.cy() };
            if !state.confirm {
                p.rbox(
                    BoxRect::new(r.x + 12.0, text_y - 5.0, 10.0, 10.0),
                    5.0,
                    RECORD_RED,
                );
            }
            let text_width =
                (if compact { r.w } else { left } - if meter { 70.0 } else { 38.0 }).max(0.0);
            let text = fitting_status(
                state.text,
                state.short_text,
                state.minimal_text,
                text_width,
                |text| p.measure(Face::Ui, 12.0, text),
            );
            p.text(
                Face::Ui,
                12.0,
                r.x + if state.confirm { 12.0 } else { 29.0 },
                text_y,
                text,
                pal.text,
                text_width,
            );
            if meter && let Some(level) = state.sound_level {
                for (i, h) in [5.0, 9.0, 13.0, 9.0, 5.0].into_iter().enumerate() {
                    p.rbox(
                        BoxRect::new(r.x + left - 32.0 + i as f32 * 5.0, r.cy() - h / 2.0, 3.0, h),
                        1.0,
                        if usize::from(level) > i * 20 {
                            pal.accent
                        } else {
                            pal.faint
                        },
                    );
                }
            }

            for i in 0..3 {
                if i == 2
                    && (state.confirm
                        || state.pause_label.is_none()
                        || recording_control_buttons_px(width, height, dpi)[2].is_empty())
                {
                    continue;
                }
                let hit = recording_control_buttons_px(width, height, dpi)[i];
                let s = scale(dpi);
                let slot = BoxRect::new(
                    r.x + hit.x as f32 / s,
                    r.y + hit.y as f32 / s,
                    hit.w as f32 / s,
                    hit.h as f32 / s,
                );
                if state.hover == Some(i) || state.pressed == Some(i) {
                    p.rbox(
                        slot,
                        5.0,
                        if state.pressed == Some(i) {
                            pal.press
                        } else {
                            pal.hover
                        },
                    );
                }
                let label = if state.confirm {
                    if i == 0 { "Discard" } else { "Keep recording" }
                } else if i == 2 {
                    state.pause_label.unwrap_or("")
                } else if i == 0 {
                    "Stop"
                } else {
                    "Discard"
                };
                if !state.confirm && i != 2 {
                    p.icon(
                        if i == 0 { glyph::STOP } else { glyph::DELETE },
                        14.0,
                        slot.x + 13.0,
                        slot.cy(),
                        pal.text,
                    );
                }
                p.text_center(
                    Face::Semibold,
                    11.0,
                    BoxRect::new(
                        slot.x + if state.confirm || i == 2 { 0.0 } else { 14.0 },
                        slot.y,
                        slot.w - if state.confirm || i == 2 { 0.0 } else { 14.0 },
                        slot.h,
                    ),
                    label,
                    pal.text,
                );
            }
        }
        Art::Cross(vertical) => {
            p.fill(r, DARK.page);
            p.fill(
                BoxRect::new(
                    r.x,
                    r.y,
                    if vertical { p.px() } else { r.w },
                    if vertical { r.h } else { p.px() },
                ),
                LIGHT.page,
            );
        }
        Art::Outline => p.fill(r, pal.accent),
        Art::Corner(shape, corner) => {
            let inside = Rounded {
                frame: Rect::new(
                    shape.frame.x + 1,
                    shape.frame.y + 1,
                    shape.frame.w - 2,
                    shape.frame.h - 2,
                ),
                radius: (shape.radius - 1).max(0),
            };
            let pixel = p.px();
            for y in 0..corner.h {
                for x in 0..corner.w {
                    let at = Pt::new(corner.x + x, corner.y + y);
                    let alpha = shape.alpha(at).saturating_sub(inside.alpha(at));
                    if alpha != 0 {
                        p.fill_a(
                            BoxRect::new(
                                r.x + x as f32 * pixel,
                                r.y + y as f32 * pixel,
                                pixel,
                                pixel,
                            ),
                            pal.accent,
                            f32::from(alpha) / 255.0,
                        );
                    }
                }
            }
        }
        Art::Handle => p.frame(r, 2.0, pal.page, pal.accent),
        Art::Label(text) => {
            p.rbox(r, 4.0, DARK.popup);
            p.text_center(Face::Semibold, 12.0, r, text, DARK.text);
        }
        Art::Notice(text) => {
            p.frame(r, 13.0, pal.popup, pal.popup_line);
            p.text_center(Face::Semibold, 12.0, r, text, pal.text);
        }
        Art::Loupe(at, pixels) => {
            p.frame(r, 8.0, pal.popup, pal.popup_line);
            let side = 132.0;
            let grid = BoxRect::new(r.cx() - side / 2.0, r.y + 6.0, side, side);
            let cell = side / LOUPE_SIDE as f32;
            for (i, &pixel) in pixels.iter().enumerate() {
                p.fill(
                    BoxRect::new(
                        grid.x + (i % LOUPE_SIDE) as f32 * cell,
                        grid.y + (i / LOUPE_SIDE) as f32 * cell,
                        cell,
                        cell,
                    ),
                    mdshared_ui::gfx::rgb(pixel & 0xff_ffff),
                );
            }
            for n in 1..LOUPE_SIDE {
                let offset = n as f32 * cell;
                p.fill_a(
                    BoxRect::new(grid.x + offset, grid.y, p.px(), side),
                    [0; 3],
                    0.32,
                );
                p.fill_a(
                    BoxRect::new(grid.x, grid.y + offset, side, p.px()),
                    [0; 3],
                    0.32,
                );
            }
            let centre = BoxRect::new(grid.x + 5.0 * cell, grid.y + 5.0 * cell, cell, cell);
            let old = p.clip(centre.inset(-2.0));
            for line in [
                BoxRect::new(centre.x - 1.0, centre.y - 1.0, centre.w + 2.0, 2.0),
                BoxRect::new(centre.x - 1.0, centre.bottom() - 1.0, centre.w + 2.0, 2.0),
                BoxRect::new(centre.x - 1.0, centre.y, 2.0, centre.h),
                BoxRect::new(centre.right() - 1.0, centre.y, 2.0, centre.h),
            ] {
                p.fill(line, [255; 3]);
            }
            p.restore(old);
            let colour = pixels[60] & 0xff_ffff;
            let rgb = mdshared_ui::gfx::rgb(colour);
            let y = grid.bottom();
            p.text(
                Face::Semibold,
                12.0,
                r.x + 8.0,
                y + 16.0,
                &format!("#{colour:06X}"),
                pal.text,
                72.0,
            );
            p.text_right(
                Face::Ui,
                12.0,
                r.right() - 8.0,
                y + 16.0,
                &format!("{} {} {}", rgb[0], rgb[1], rgb[2]),
                pal.muted,
            );
            p.text(
                Face::Ui,
                12.0,
                r.x + 8.0,
                y + 37.0,
                &format!("{}, {}", at.x, at.y),
                pal.muted,
                84.0,
            );
            p.text_right(
                Face::Ui,
                11.0,
                r.right() - 8.0,
                y + 37.0,
                "C copies",
                pal.muted,
            );
        }
        Art::Thumbnail(image) => {
            p.frame(r, 8.0, pal.popup, pal.popup_line);
            let body = r.inset(6.0);
            let scale = (body.w / image.width as f32).min((body.h - 20.0) / image.height as f32);
            let (w, h) = (image.width as f32 * scale, image.height as f32 * scale);
            p.image(
                &image.rgba,
                image.width,
                image.height,
                BoxRect::new(r.cx() - w / 2.0, body.y + (body.h - 20.0 - h) / 2.0, w, h),
                4.0,
                1.0,
            );
            p.text_center(
                Face::Ui,
                11.0,
                BoxRect::new(body.x, body.bottom() - 20.0, body.w, 20.0),
                "Click to edit · Drag to share",
                pal.text,
            );
        }
        Art::Countdown(digit) => {
            p.frame(r, 20.0, pal.popup, pal.accent);
            p.text_center(Face::Semibold, 56.0, r, &digit.to_string(), pal.text);
        }
        Art::RecordBar(state) => {
            p.frame(r, 8.0, pal.popup, pal.popup_line);
            let scale = state.bar.rect.h as f32 / r.h;
            for &(cell, rect) in &state.bar.cells {
                let slot = BoxRect::new(
                    r.x + (rect.x - state.bar.rect.x) as f32 / scale,
                    r.y + 4.0,
                    rect.w as f32 / scale,
                    r.h - 8.0,
                );
                let hot = state.hover == Some(cell);
                let down = state.pressed == Some(cell);
                if cell == Cell::Record {
                    let fill = if down {
                        mdshared_ui::gfx::mix(RECORD_RED, [0; 3], 0.3)
                    } else {
                        RECORD_RED
                    };
                    p.rbox(slot, 5.0, fill);
                    let label = cell.label(state.options, state.bar.compact);
                    p.text_center(Face::Semibold, 12.0, slot, label, [255; 3]);
                } else {
                    let offered = cell != Cell::Hdr || state.bar.hdr;
                    let on = offered && cell.on(state.options);
                    if on {
                        p.rbox(slot, 5.0, pal.on);
                    } else if offered && (hot || down) {
                        p.rbox(slot, 5.0, if down { pal.press } else { pal.hover });
                    }
                    let ink = match (offered, on) {
                        (false, _) => pal.faint,
                        (_, true) => pal.text,
                        (_, false) => pal.muted,
                    };
                    let label = cell.label(state.options, state.bar.compact);
                    p.text_center(Face::Semibold, 12.0, slot, label, ink);
                }
            }
        }
        Art::Toolbar(hover, press) => {
            p.frame(r, 8.0, pal.popup, pal.popup_line);
            for (i, button) in BUTTONS.into_iter().enumerate() {
                let slot = BoxRect::new(r.x + i as f32 * r.w / 3.0, r.y, r.w / 3.0, r.h).inset(4.0);
                icon_button::draw(
                    p,
                    pal,
                    slot,
                    button.glyph(),
                    button::Look {
                        hovered: hover == Some(button),
                        pressed: press == Some(button),
                        default: button == Button::Copy,
                        ..Default::default()
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_recording_labels_render_at_wide_and_compact_breakpoints() {
        let mut draw = Draw::recording(true);
        for width in [650, 450, 449, 360] {
            let height = recording_controls_height(width);
            for confirm in [false, true] {
                let view = RecordingControls {
                    text: if confirm {
                        "Discard recording?"
                    } else {
                        "Paused – window hidden  Sound lost  1:02:03  1.2 GB  Drops 12  Safe up to 1:02:00  Sound 45%"
                    },
                    short_text: "Paused 1:02:03 Sound 45%",
                    minimal_text: "1:02:03 Sound 45%",
                    sound_level: Some(45),
                    confirm,
                    pause_label: Some("Resume"),
                    hover: None,
                    pressed: None,
                };
                assert!(
                    draw.recording_controls(Rect::new(0, 0, width, height), 96, &view)
                        .is_some()
                );
            }
        }
    }
    #[test]
    fn control_device_bounds_round_each_edge_at_fractional_dpi() {
        let bounds = recording_control_buttons_px(813, 55, 120);
        let logical = recording_control_buttons(650, 44);
        for (actual, logical) in bounds.into_iter().zip(logical) {
            assert_eq!(actual.x, (logical.x as f32 * 1.25).round() as i32);
            assert_eq!(
                actual.right(),
                ((logical.x + logical.w) as f32 * 1.25).round() as i32
            );
            assert_eq!(actual.y, (logical.y as f32 * 1.25).round() as i32);
            assert_eq!(
                actual.bottom(),
                ((logical.y + logical.h) as f32 * 1.25).round() as i32
            );
        }
    }
    #[test]
    fn medium_width_bar_remains_one_row() {
        assert_eq!(recording_controls_height(400), 44);
        assert_eq!(recording_controls_height(359), 176);
    }
    #[test]
    fn status_uses_measured_short_form_before_sound_is_clipped() {
        let full =
            "Paused – window hidden  1:02:03  1.2 GB  Drops 12  Safe up to 1:02:00  Sound 45%";
        let short = "Paused  1:02:03 Sound 45%";
        assert_eq!(
            fitting_status(full, short, "1:02:03 Sound 45%", 295.0, |s| s.len() as f32
                * 6.0),
            short
        );
    }
    #[test]
    fn painted_hover_is_contained_in_the_device_hit_rectangle() {
        let mut draw = Draw::recording(true);
        for dpi in [106, 120, 144, 168] {
            for logical_width in [300, 650, 651, 652, 653] {
                let w = (logical_width * dpi + 48) / 96;
                let h = (recording_controls_height(logical_width) * dpi + 48) / 96;
                let mut view = RecordingControls {
                    text: "0:12",
                    short_text: "0:12",
                    minimal_text: "0:12",
                    sound_level: None,
                    confirm: false,
                    pause_label: Some("Pause"),
                    hover: None,
                    pressed: None,
                };
                let base = draw
                    .recording_controls(Rect::new(0, 0, w, h), dpi as u32, &view)
                    .unwrap();
                view.hover = Some(2);
                let hover = draw
                    .recording_controls(Rect::new(0, 0, w, h), dpi as u32, &view)
                    .unwrap();
                let hit = recording_control_buttons_px(w, h, dpi as u32)[2];
                let mut changed = 0;
                let mut min_x = w;
                let mut min_y = h;
                let mut max_x = 0;
                let mut max_y = 0;
                for (i, (a, b)) in base
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(hover.bgra.as_chunks::<4>().0.iter())
                    .enumerate()
                {
                    if a != b {
                        let p = Pt::new(i as i32 % w, i as i32 / w);
                        assert!(hit.contains(p), "{dpi} {p:?} {hit:?}");
                        min_x = min_x.min(p.x);
                        min_y = min_y.min(p.y);
                        max_x = max_x.max(p.x);
                        max_y = max_y.max(p.y);
                        changed += 1;
                    }
                }
                assert!(changed > 0);
                assert_eq!(
                    (min_x, min_y, max_x + 1, max_y + 1),
                    (hit.x, hit.y, hit.right(), hit.bottom()),
                    "{dpi}"
                );
            }
        }
    }
    #[test]
    fn recording_furniture_has_transparent_corners_and_dashes() {
        let mut draw = Draw::recording(true);
        let bar = draw
            .recording_controls(
                Rect::new(0, 0, 650, 44),
                96,
                &RecordingControls {
                    text: "0:12",
                    short_text: "0:12",
                    minimal_text: "0:12",
                    sound_level: Some(40),
                    confirm: false,
                    pause_label: Some("Pause"),
                    hover: None,
                    pressed: None,
                },
            )
            .unwrap();
        assert_eq!(bar.bgra[3], 0);
        assert!(
            bar.bgra
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] == 255)
        );
        let edge = draw
            .recording_edge(Rect::new(0, 0, 52, 2), 96, true)
            .unwrap();
        assert!(
            edge.bgra
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] == 0)
        );
        assert!(
            edge.bgra
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] == 255)
        );
    }

    fn contains(sprite: &Sprite, rgb: [u8; 3]) -> bool {
        sprite
            .bgra
            .as_chunks::<4>()
            .0
            .contains(&[rgb[2], rgb[1], rgb[0], 255])
    }

    #[test]
    fn the_record_bar_places_below_hits_each_cell_and_draws_in_red() {
        let bounds = Rect::new(-1920, 0, 1920, 1080);
        let sel = Rect::new(-1000, 100, 300, 200);
        let bar = RecordBar::place(bounds, sel, 96).unwrap();
        assert!(bar.rect().y >= sel.bottom());
        for (cell, _) in &bar.cells {
            let r = bar.cell_rect(*cell).unwrap();
            assert_eq!(bar.hit(Pt::new(r.x + r.w / 2, r.y + r.h / 2)), Some(*cell));
        }
        assert_eq!(bar.hit(Pt::new(0, 0)), None);
        let mut draw = Draw::recording(true);
        let options = Options::default();
        let sprite = draw
            .record_bar(bounds, 96, &bar, &options, None, None)
            .unwrap();
        assert!(contains(&sprite, [0xe5, 0x48, 0x4d]));
        assert!(draw.countdown(bounds, 96, Pt::new(-800, 200), 3).is_some());
        // Too small a display leaves the bar out.
        assert!(
            RecordBar::place(Rect::new(0, 0, 300, 300), Rect::new(10, 10, 50, 50), 96).is_none()
        );
    }

    #[test]
    fn the_record_bar_shows_the_codec_and_offers_hdr_only_when_told_to() {
        let bounds = Rect::new(0, 0, 1920, 1080);
        let sel = Rect::new(100, 100, 300, 200);
        let mut draw = Draw::recording(true);
        let h264 = Options::default();
        let hevc = Options {
            codec: Codec::Hevc,
            keep_hdr: true,
            ..h264
        };
        // The pixels of one cell.
        let mut cell = |options: &Options, hdr: bool, cell: Cell, hover: Option<Cell>| {
            let bar = RecordBar::place(bounds, sel, 96).unwrap().with_hdr(hdr);
            let sprite = draw
                .record_bar(bounds, 96, &bar, options, hover, None)
                .unwrap();
            let (whole, part) = (bar.rect(), bar.cell_rect(cell).unwrap());
            let pixels = sprite.bgra.as_chunks::<4>().0;
            (part.y..part.bottom())
                .flat_map(|y| (part.x..part.right()).map(move |x| (x, y)))
                .map(|(x, y)| pixels[((y - whole.y) * whole.w + x - whole.x) as usize])
                .collect::<Vec<_>>()
        };
        assert_ne!(
            cell(&h264, true, Cell::Codec, None),
            cell(&hevc, true, Cell::Codec, None)
        );
        let on = cell(&hevc, true, Cell::Hdr, None);
        let faint = cell(&hevc, false, Cell::Hdr, None);
        assert_ne!(on, faint);
        // Where HDR cannot be kept the cell looks the same whatever was saved or is hovered.
        assert_eq!(faint, cell(&h264, false, Cell::Hdr, None));
        assert_eq!(faint, cell(&hevc, false, Cell::Hdr, Some(Cell::Hdr)));
    }

    #[test]
    fn a_narrow_display_gets_the_whole_bar_with_shorter_labels() {
        let sel = Rect::new(10, 10, 50, 50);
        let full = RecordBar::place(Rect::new(0, 0, 1920, 1080), sel, 96).unwrap();
        // A 1920 pixel display at 250 percent has 768 logical pixels.
        let narrow = RecordBar::place(Rect::new(0, 0, 768, 432), sel, 96).unwrap();
        assert!(!full.compact && narrow.compact);
        // The compact bar needs no more room than the bar did before the codec was on it.
        assert!(
            full.rect().w > 768 && narrow.rect().w <= 720,
            "{:?}",
            narrow.rect()
        );
        for bar in [full, narrow] {
            let mut end = bar.rect().x;
            for cell in CELLS {
                let r = bar.cell_rect(cell).unwrap();
                assert!(r.x >= end && r.w > 0, "{cell:?}");
                end = r.right();
            }
            assert!(end <= bar.rect().right());
        }
    }

    #[test]
    fn controls_render_in_both_palettes_and_hit_the_drawn_buttons() {
        let bounds = Rect::new(-100, 0, 400, 300);
        let rect = Rect::new(20, 30, 100, 80);
        let bar = Bar::place(bounds, rect, 96).unwrap();
        assert_eq!(bar.hit(Pt::new(30, 121)), Some(Button::Copy));
        assert_eq!(bar.hit(Pt::new(20, 30)), None);
        assert!(Bar::place(bounds, Rect::new(0, 0, 0, 0), 96).is_none());
        for (dark, pal) in [(true, DARK), (false, LIGHT)] {
            let mut draw = Draw::new(dark);
            let mut look = Look {
                bounds,
                dpi: 96,
                pointer: Pt::new(180, 25),
                selected: Some(rect),
                proposed: None,
                rounded: None,
                bar: Some(bar),
                pressed: None,
                size_label: true,
                frame_only: false,
                hint: None,
                size: "",
            };
            let normal = draw.aim(&look);
            assert_eq!(normal.len(), 17);
            assert!(
                normal[..2]
                    .iter()
                    .all(|hair| contains(hair, DARK.page) && contains(hair, LIGHT.page))
            );
            assert!(contains(&normal[2], DARK.popup));
            let outline = &normal[3];
            assert_eq!(
                outline.bgra[..4],
                [pal.accent[2], pal.accent[1], pal.accent[0], 255]
            );
            look.pointer = Pt::new(30, 121);
            let hovered = draw.aim(&look);
            assert_eq!(hovered.len(), 15);
            let toolbar = hovered.iter().find(|piece| piece.rect == bar.rect).unwrap();
            assert!(contains(toolbar, pal.hover));
            assert!(
                normal[7..15]
                    .iter()
                    .all(|handle| contains(handle, pal.page))
            );
            assert!(normal[15..].iter().any(|label| contains(label, DARK.popup)));
            look.pressed = Some(Button::Copy);
            let pressed = draw.aim(&look);
            assert_ne!(
                toolbar.bgra,
                pressed
                    .iter()
                    .find(|piece| piece.rect == bar.rect)
                    .unwrap()
                    .bgra
            );
            for sprite in &normal {
                assert!(sprite.bgra.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
            }
            let notice = draw.notice(bounds, look.pointer, 144, "Saved").unwrap();
            assert_eq!(notice.bgra[3], 0);
            assert!(
                notice
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| *p == [pal.popup[2], pal.popup[1], pal.popup[0], 255])
            );
            assert!(draw.notice(bounds, look.pointer, 96, "").is_none());
        }
    }

    #[test]
    fn layout_stays_inside_small_and_negative_origin_displays() {
        let bounds = Rect::new(-400, -200, 300, 240);
        let selection = Rect::new(-110, -4, 250, 230);
        let bar = Bar::place(bounds, selection, 144).unwrap();
        assert_eq!(bar.rect.intersect(bounds), Some(bar.rect));
        assert!(bar.rect.bottom() <= selection.y);
        for (slot, button) in bar.slots.into_iter().zip(BUTTONS) {
            assert_eq!(bar.hit(Pt::new(slot.x, slot.y)), Some(button));
        }
        assert!(bar.hit(Pt::new(bar.rect.right(), bar.rect.y)).is_none());
        assert!(Bar::place(Rect::new(0, 0, 2, 60), selection, 96).is_none());
        let small = Rect::new(-100, -90, 15, 20);
        let squeezed = Bar::place(small, selection, 144).unwrap();
        assert_eq!(squeezed.rect, small);
    }

    #[test]
    fn repeat_outline_only_draws_the_selected_pieces() {
        let left = Rect::new(0, 10, 48, 46);
        let right = Rect::new(52, 0, 48, 30);
        let selected = left.union(right);
        let look = Look {
            bounds: selected,
            dpi: 96,
            pointer: Pt::default(),
            selected: Some(selected),
            proposed: None,
            rounded: None,
            bar: None,
            pressed: None,
            size_label: false,
            frame_only: true,
            hint: None,
            size: "",
        };
        for dark in [false, true] {
            let sprites = Draw::new(dark).aim_pieces(&look, Some(&[left, right]));
            assert_eq!(sprites.len(), 8);
            assert!(sprites.iter().all(|sprite| {
                [left, right]
                    .iter()
                    .any(|part| part.intersect(sprite.rect) == Some(sprite.rect))
            }));
        }
    }

    fn references(dark: bool, dpi: u32) {
        use mdshared_text::image::{self, Image, Limits};
        let mut draw = Draw::new(dark);
        let bounds = Rect::new(0, 0, 380, 246);
        let selection = Rect::new(38, 54, 195, 95);
        let bar = Bar::place(bounds, selection, dpi).unwrap();
        let mut look = Look {
            bounds,
            dpi,
            pointer: Pt::new(12, 17),
            selected: Some(selection),
            proposed: None,
            rounded: None,
            bar: Some(bar),
            pressed: None,
            size_label: true,
            frame_only: false,
            hint: None,
            size: "",
        };
        let mut sprites = draw.aim(&look);
        let normal = sprites.pop().unwrap();
        let label = sprites.pop().unwrap();
        let handle = &sprites[7];
        let outline = &sprites[3];
        let plate = &sprites[2];
        look.pointer = Pt::new(bar.slots[1].x + 2, bar.rect.y + 2);
        let hover = draw.aim(&look);
        let tooltip = hover.last().unwrap();
        look.pressed = Some(Button::Save);
        let pressed = draw.aim(&look);
        let notice = draw
            .notice(bounds, Pt::new(20, 30), dpi, "Copied 195 × 95")
            .unwrap();
        look.pointer = Pt::new(50, 43);
        look.hint = Some("Not built yet");
        let unavailable = draw.aim(&look);
        let patch = std::array::from_fn(|i| if i % 11 > 3 { 0x2da44e } else { 0x15181e });
        let loupe = draw
            .loupe(Rect::new(0, 0, 760, 600), Pt::new(740, 580), dpi, &patch)
            .unwrap();
        let art = Image::new(48, 28, [37, 126, 218, 255].repeat(48 * 28)).unwrap();
        let thumb = draw.thumbnail(bounds, dpi, &art).unwrap();
        let round = Rounded {
            frame: Rect::new(3, 3, 70, 40),
            radius: 8,
        };
        let mut sample = Vec::new();
        draw.piece(
            &mut sample,
            bounds,
            Rect::new(3, 3, 8, 8),
            dpi,
            Art::Corner(round, Rect::new(3, 3, 8, 8)),
        );
        let controls = [
            &sample[0],
            &loupe,
            &thumb,
            &normal,
            &hover[hover.len() - 2],
            &pressed[pressed.len() - 2],
            &label,
            plate,
            handle,
            outline,
            &notice,
            tooltip,
            unavailable.last().unwrap(),
        ];
        let width = 360usize;
        let height = controls
            .iter()
            .map(|control| control.rect.h as usize + 4)
            .sum::<usize>();
        let mut rgba = vec![0; width * height * 4];
        let mut top = 0;
        for control in controls {
            let w = control.rect.w as usize;
            assert!(w <= width);
            for (i, &[b, g, r, a]) in control.bgra.as_chunks::<4>().0.iter().enumerate() {
                let dst = ((top + i / w) * width + i % w) * 4;
                rgba[dst..dst + 4].copy_from_slice(&[r, g, b, a]);
            }
            top += control.rect.h as usize + 4;
        }
        let rendered = Image::new(width as u32, height as u32, rgba).unwrap();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
        let path = dir.join(format!(
            "controls-{}-{dpi}.png",
            if dark { "dark" } else { "light" }
        ));
        if std::env::var("MDCAP_REGEN_PIXELS").as_deref() == Ok("1") {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, image::encode_png(&rendered)).unwrap();
        }
        let expected = image::decode(&std::fs::read(&path).unwrap(), Limits::DEFAULT).unwrap();
        assert_eq!(
            (rendered.width, rendered.height),
            (expected.width, expected.height),
            "{}",
            path.display()
        );
        let diff = rendered
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.rgba.as_chunks::<4>().0)
            .position(|(a, b)| a != b);
        assert!(
            diff.is_none(),
            "{}: first differing pixel index {diff:?}",
            path.display()
        );
    }

    #[test]
    fn reference_light_96() {
        references(false, 96);
    }
    #[test]
    fn reference_dark_96() {
        references(true, 96);
    }
    #[test]
    fn reference_light_144() {
        references(false, 144);
    }
    #[test]
    fn reference_dark_144() {
        references(true, 144);
    }

    /// Run with `cargo test -p mdcap-draw specimen -- --ignored`.
    #[test]
    #[ignore = "creates PNGs for a person to inspect"]
    fn specimen() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/specimen");
        for dpi in [96, 144] {
            for (dark, palette) in [(true, DARK), (false, LIGHT)] {
                let bounds = Rect::new(0, 0, 520, 360);
                let mut draw = Draw::new(dark);
                let selection = Rect::new(72, 66, 240, 168);
                let pointer = Pt::new(145, 255);
                let mut bit = Bitmap::new(bounds.w as u32, bounds.h as u32);
                bit.clear(palette.pane);
                let mut sprites = draw.aim(&Look {
                    bounds,
                    dpi,
                    pointer,
                    selected: Some(selection),
                    proposed: None,
                    rounded: None,
                    bar: Bar::place(bounds, selection, dpi),
                    pressed: None,
                    size_label: true,
                    frame_only: false,
                    hint: None,
                    size: "",
                });
                sprites.extend(draw.notice(bounds, Pt::new(315, 120), dpi, "Copied 240 × 168"));
                for sprite in sprites {
                    let pixels = sprite.bgra.as_chunks::<4>().0;
                    for (offset, src) in pixels.iter().enumerate() {
                        let x = (sprite.rect.x as usize) + offset % sprite.rect.w as usize;
                        let y = (sprite.rect.y as usize) + offset / sprite.rect.w as usize;
                        let dst = &mut bit.pixels[(y * bounds.w as usize + x) * 4..][..4];
                        for i in 0..3 {
                            dst[i] = src[i].saturating_add(
                                (u16::from(dst[i]) * (255 - u16::from(src[3])) / 255) as u8,
                            );
                        }
                    }
                }
                bit.write_png(&dir.join(format!(
                    "overlay-{}-{dpi}.png",
                    if dark { "dark" } else { "light" }
                )))
                .unwrap();
            }
        }
    }
}
