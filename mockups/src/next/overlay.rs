//! The capture overlay (`docs/ui-design-overlay.md`): aiming, the selection and its dock, text
//! recognition, freeform, presets, the delay and the scrolling capture.

use mdcap_draw::icons;
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, mix, rgb};
use mdshared_ui::glyph;
use mdshared_ui::menu::{Item, Menu};
use mdshared_ui::overlay::Bubble;
use mdshared_ui::theme::Palette;

use super::content::{invoice_at, web_at};
use super::desk::*;
use super::ds::*;
use super::editor::{self, SWATCHES};
use super::shell::{I_CAMERA, I_TEXT_SCAN, I_VIDEO};

// ---- Icons this part adds ----------------------------------------------------------------------

/// Region: the four corners of a rectangle.
pub const I_REGION: &str = "M2.5 5.5V3a.5 .5 0 0 1 .5-.5h2.5M10.5 2.5H13a.5 .5 0 0 1 .5 .5v2.5M13.5 10.5V13a.5 .5 0 0 1-.5 .5h-2.5M5.5 13.5H3a.5 .5 0 0 1-.5-.5v-2.5";
/// Window: a frame with a title row.
pub const I_WINDOW: &str = "M3 3h10a.5 .5 0 0 1 .5 .5v9a.5 .5 0 0 1-.5 .5H3a.5 .5 0 0 1-.5-.5v-9A.5 .5 0 0 1 3 3zM2.5 6h11";
/// Screen: a display on its foot.
pub const I_SCREEN: &str = "M2.5 3h11a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5h-11a.5 .5 0 0 1-.5-.5v-7a.5 .5 0 0 1 .5-.5zM5.5 13.5h5M8 11v2.5";
/// Freeform: a lasso.
pub const I_LASSO: &str = "M8 2.5c3.3 0 5.5 1.7 5.5 4s-2.2 4-5.5 4c-.8 0-1.6-.1-2.3-.3M4.2 9.3C3.1 8.6 2.5 7.6 2.5 6.5c0-2.3 2.2-4 5.5-4M4.6 9a1.4 1.4 0 1 0 .1 2.8c1 0 1.300 1 .8 2.200";
/// Scrolling capture: a page with an arrow down.
pub const I_SCROLL: &str = "M4 2.5h8a.5 .5 0 0 1 .5 .5v10a.5 .5 0 0 1-.5 .5H4a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM8 5v6M5.8 8.8L8 11l2.2-2.200";
/// The pointer as a layer.
pub const I_POINTER: &str = "M4 2.5l8 5.500-3.600 .7 2 3.800-1.700 .9-2-3.800L4 12z";
/// A fixed size: a rectangle with its two measures.
pub const I_SIZE: &str = "M2.5 2.5h8v6h-8zM2.5 12h8M2.5 11v2M10.500 11v2M13.5 2.5v6M12.5 2.5h2M12.5 8.5h2";
pub const I_QR: &str = "M2.5 2.5h4v4h-4zM9.5 2.5h4v4h-4zM2.5 9.5h4v4h-4zM9.5 9.5h1.5v1.5H9.5zM12 12h1.5v1.5H12zM12 9.5h1.5M9.5 12v1.5";

// ---- The mode bar (aiming) ---------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Region,
    Window,
    Freeform,
}

pub struct ModeBar<'a> {
    pub mode: Mode,
    pub size: Option<&'a str>,
    pub size_open: bool,
    pub delay: Option<&'a str>,
    pub delay_open: bool,
    pub record: bool,
    pub hover: Option<usize>,
}

impl Default for ModeBar<'_> {
    fn default() -> Self {
        ModeBar { mode: Mode::Region, size: None, size_open: false, delay: None, delay_open: false, record: false, hover: None }
    }
}

pub struct ModeRects {
    pub rect: Rect,
    pub cells: [Rect; 4],
    pub size: Rect,
    pub delay: Rect,
}

pub const BAR_Y: f32 = 12.0;
pub const DOCK_H: f32 = 44.0;
pub const CELL_W: f32 = 36.0;

/// The mode bar: at the top middle of the display the pointer is on, while aiming. What to take
/// (region, window, screen, freeform), how (a size, a delay), and which kind (picture, video).
/// Size and delay are icons until one is set; then the cell shows the value.
pub fn mode_bar(p: &mut Painter, pal: &Palette, m: &ModeBar) -> ModeRects {
    let value_w = |p: &mut Painter, v: Option<&str>| match v {
        Some(l) => 10.0 + 22.0 + p.measure(Face::Ui, T_BODY, l) + 10.0,
        None => CELL_W,
    };
    let size_w = value_w(p, m.size);
    let delay_w = value_w(p, m.delay);
    const KIND_W: f32 = 76.0;
    let name = match m.mode {
        Mode::Region => "Region",
        Mode::Window => "Window",
        Mode::Freeform => "Freeform",
    };
    let name_w = p.measure(Face::Ui, T_BODY, name) + 8.0;
    let w = 4.0 + 4.0 * CELL_W + name_w + 9.0 + size_w + delay_w + 9.0 + 2.0 + KIND_W + 6.0;
    let rect = Rect::new(((W - w) / 2.0).round(), BAR_Y, w, DOCK_H);
    panel(p, pal, rect, R_DOCK);
    let cy = rect.cy();
    let mut x = rect.x + 4.0;
    let mut cells = [Rect::new(0.0, 0.0, 0.0, 0.0); 4];
    let on = if m.record { Cell::Red } else { Cell::On };
    for (i, (icon, mode)) in [(I_REGION, Some(Mode::Region)), (I_WINDOW, Some(Mode::Window)), (I_SCREEN, None), (I_LASSO, Some(Mode::Freeform))].into_iter().enumerate() {
        // The chosen mode carries its name; the others are icons with a tip.
        let chosen = mode == Some(m.mode);
        let r = Rect::new(x, rect.y + 4.0, CELL_W + if chosen { name_w } else { 0.0 }, CELL_W);
        if chosen {
            value_cell(p, pal, x, cy, Some(icon), name, false, on);
        } else {
            // Freeform has no meaning for a recording.
            let st = if m.record && i == 3 {
                Cell::Off
            } else if m.hover == Some(i) {
                Cell::Hover
            } else {
                Cell::Rest
            };
            cell(p, pal, r, icon, st);
        }
        cells[i] = r;
        x += r.w;
    }
    divider(p, pal, x + 4.0, cy);
    x += 9.0;
    let size = Rect::new(x, rect.y + 4.0, size_w, CELL_W);
    match m.size {
        Some(l) => {
            value_cell(p, pal, x, cy, Some(I_SIZE), l, false, on);
        }
        None => cell(p, pal, size, I_SIZE, if m.size_open { Cell::Hover } else { Cell::Rest }),
    }
    x += size_w;
    let delay = Rect::new(x, rect.y + 4.0, delay_w, CELL_W);
    match m.delay {
        Some(l) => {
            value_cell(p, pal, x, cy, Some(glyph::CLOCK), l, false, on);
        }
        None => cell(p, pal, delay, glyph::CLOCK, if m.delay_open { Cell::Hover } else { Cell::Rest }),
    }
    x += delay_w;
    divider(p, pal, x + 4.0, cy);
    x += 9.0 + 2.0;
    // Picture or video: a switch of two, not a third pair of tool cells.
    let track = Rect::new(x, cy - 15.0, KIND_W, 30.0);
    p.rbox(track, 8.0, mix(pal.popup, pal.text, if pal.dark { 0.10 } else { 0.07 }));
    let half = KIND_W / 2.0;
    let knob = Rect::new(track.x + 2.0 + if m.record { half - 2.0 } else { 0.0 }, track.y + 2.0, half, 26.0);
    p.rbox(knob.inset(-1.0), 7.0, mix(pal.popup, pal.text, if pal.dark { 0.24 } else { 0.16 }));
    p.rbox(knob, 6.0, if pal.dark { mix(pal.popup, WHITE, 0.14) } else { WHITE });
    let red = if pal.dark { rgb(0xFF8589) } else { rgb(0xCE2C31) };
    p.icon(I_CAMERA, 16.0, track.x + 2.0 + half / 2.0, cy, if m.record { pal.muted } else { pal.accent });
    p.icon(I_VIDEO, 16.0, track.right() - 2.0 - half / 2.0, cy, if m.record { red } else { pal.muted });
    ModeRects { rect, cells, size, delay }
}

// ---- The loupe ---------------------------------------------------------------------------------

pub const LOUPE_CELL: f32 = 12.0;
pub const LOUPE_N: usize = 11;

/// The loupe: 11 by 11 pixels at ten times, the middle one ringed, and under it one plate with
/// the colour and the position. `pixel(i, j)` gives the made-up pixels.
pub fn loupe(p: &mut Painter, x: f32, y: f32, pixel: impl Fn(usize, usize) -> Rgb, hex: &str, pos: &str) -> Rect {
    let side = LOUPE_CELL * LOUPE_N as f32;
    let r = Rect::new(x, y, side, side);
    let whole = Rect::new(r.x - 3.0, r.y - 3.0, side + 6.0, side + 6.0 + 30.0);
    p.soft_shadow(whole, 9.0, &[mdshared_ui::gfx::Shade::new(0.0, 8.0, 22.0, 0.45), mdshared_ui::gfx::Shade::new(0.0, 1.0, 3.0, 0.35)], 1.0);
    p.rbox_a(whole.inset(-1.0), 10.0, WHITE, 0.16);
    p.rbox(whole, 9.0, PLATE);
    let old = p.clip(r);
    for j in 0..LOUPE_N {
        for i in 0..LOUPE_N {
            p.fill(Rect::new(r.x + i as f32 * LOUPE_CELL, r.y + j as f32 * LOUPE_CELL, LOUPE_CELL, LOUPE_CELL), pixel(i, j));
        }
    }
    for k in 1..LOUPE_N {
        let t = k as f32 * LOUPE_CELL;
        p.fill_a(Rect::new(r.x + t, r.y, 1.0, side), BLACK, 0.10);
        p.fill_a(Rect::new(r.x, r.y + t, side, 1.0), BLACK, 0.10);
    }
    p.restore(old);
    p.round_off(r, 6.0, PLATE);
    let mid = Rect::new(r.x + 5.0 * LOUPE_CELL, r.y + 5.0 * LOUPE_CELL, LOUPE_CELL + 1.0, LOUPE_CELL + 1.0);
    border(p, mid, 1.0, BLACK, 0.9);
    border(p, mid.inset(-1.0), 1.0, WHITE, 1.0);
    let cy = r.bottom() + 3.0 + 15.0;
    let c = pixel(5, 5);
    p.rbox(Rect::new(r.x + 4.0, cy - 7.0, 14.0, 14.0), 3.0, WHITE);
    p.rbox(Rect::new(r.x + 5.0, cy - 6.0, 12.0, 12.0), 2.0, c);
    p.text(Face::Mono, T_META, r.x + 24.0, cy, hex, WHITE, 70.0);
    p.text_right(Face::Ui, T_MICRO, r.right() - 3.0, cy, pos, rgb(0xB9BEC6));
    whole
}

// ---- The dock on the overlay -------------------------------------------------------------------

type Group = &'static [(&'static str, &'static str)];

const G_SELECT: Group = &[(icons::SELECT, "Move and resize · V")];
const G_DRAW: Group = &[
    (icons::ARROW, "Arrow · A"),
    (icons::RECT, "Rectangle · R"),
    (icons::ELLIPSE, "Ellipse · E"),
    (icons::PEN, "Pen · D"),
    (icons::MARKER, "Highlighter · H"),
    (icons::TEXT, "Text · T"),
];
const G_MARK: Group = &[
    (icons::STEP, "Step number · N"),
    (icons::CALLOUT, "Callout · B"),
    (icons::REDACT, "Redact · Shift+X"),
    (icons::SPOTLIGHT, "Spotlight · G"),
    (icons::MAGNIFIER, "Magnifier · M"),
];
const G_MORE: Group = &[(glyph::MORE, "More tools")];
const G_HISTORY: Group = &[(glyph::UNDO, "Undo · Ctrl+Z"), (glyph::REDO, "Redo · Ctrl+Y")];

/// Where the dock goes relative to the selection.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
    Under,
    Over,
    Inside,
}

pub struct DockSpec<'a> {
    pub tool: Option<&'a str>,
    /// The options row: the tool's name.
    pub options: Option<&'a str>,
    pub object: bool,
    pub hover: Option<&'a str>,
    pub undo: bool,
}

impl Default for DockSpec<'_> {
    fn default() -> Self {
        DockSpec { tool: Some(icons::SELECT), options: None, object: false, hover: None, undo: false }
    }
}

pub struct DockOut {
    pub rect: Rect,
    pub side: Side,
    pub cells: Vec<(Rect, &'static str)>,
}

const DELIVER: [(&str, &str); 3] = [(I_TEXT_SCAN, "Copy text · Ctrl+T"), (glyph::PIN, "Pin · Ctrl+P"), (glyph::SAVE, "Save · Ctrl+S")];
const TAIL: [(&str, &str); 2] = [(glyph::MORE, "More"), (glyph::CLOSE, "Close · Esc")];
pub const GAP: f32 = 10.0;
pub const OPTIONS_H: f32 = 40.0;

fn tools_width(groups: &[Group]) -> f32 {
    let cells: usize = groups.iter().map(|g| g.len()).sum();
    cells as f32 * CELL_W + (groups.len() - 1) as f32 * 9.0
}

/// The dock under (or over, or inside) the selection `sel`, kept inside `bounds` (the work
/// area). The tools at the left as in the editor, then delivery: Copy text, Pin, Save, the one
/// accent button **Copy**, More and Close. The tools' row is the row next to the selection and
/// never moves; the chosen tool's options open on the side away from the selection.
pub fn dock(p: &mut Painter, pal: &Palette, sel: Rect, bounds: Rect, d: &DockSpec) -> DockOut {
    let copy_w = button::width_with_icon(p, "Copy", Kind::Primary);
    let deliver_w = 9.0 + DELIVER.len() as f32 * CELL_W + 6.0 + copy_w + 6.0 + TAIL.len() as f32 * CELL_W;
    let room = bounds.w - 16.0;
    let mut groups = vec![G_SELECT, G_DRAW, G_MARK, G_MORE, G_HISTORY];
    if 8.0 + tools_width(&groups) + deliver_w > room {
        groups = vec![G_SELECT, G_DRAW, G_MORE, G_HISTORY];
    }
    let w = 8.0 + tools_width(&groups) + deliver_w;
    let h = DOCK_H + if d.options.is_some() { OPTIONS_H } else { 0.0 };
    // Room is asked for both rows, so that choosing a tool never makes the dock change sides.
    let need = GAP + DOCK_H + OPTIONS_H + 8.0;
    let side = if sel.bottom() + need <= bounds.bottom() {
        Side::Under
    } else if sel.y - need >= bounds.y {
        Side::Over
    } else {
        Side::Inside
    };
    let x = (sel.cx() - w / 2.0).round().clamp(bounds.x + 8.0, bounds.right() - 8.0 - w);
    // `tools` is the row next to the selection.
    let (rect, tools_y, opts_y) = match side {
        Side::Under => (Rect::new(x, sel.bottom() + GAP, w, h), sel.bottom() + GAP, sel.bottom() + GAP + DOCK_H),
        Side::Over => (Rect::new(x, sel.y - GAP - h, w, h), sel.y - GAP - DOCK_H, sel.y - GAP - h),
        Side::Inside => {
            let b = sel.bottom().min(bounds.bottom()) - 16.0;
            (Rect::new(x, b - h, w, h), b - DOCK_H, b - h)
        }
    };
    panel(p, pal, rect, R_DOCK);
    if let Some(name) = d.options {
        options(p, pal, Rect::new(rect.x, opts_y, rect.w, OPTIONS_H), name, d.object);
        let line_y = if opts_y > tools_y { opts_y } else { tools_y };
        hline(p, pal.popup_line, rect.x, line_y, rect.w);
    }
    let cy = tools_y + DOCK_H / 2.0;
    let mut cells = Vec::new();
    let mut x = rect.x + 4.0;
    for (gi, g) in groups.iter().enumerate() {
        if gi > 0 {
            divider(p, pal, x + 4.0, cy);
            x += 9.0;
        }
        for (icon, tip) in g.iter() {
            let r = Rect::new(x, tools_y + 4.0, CELL_W, CELL_W);
            let off = *icon == glyph::REDO || (*icon == glyph::UNDO && !d.undo);
            let st = if off {
                Cell::Off
            } else if d.tool == Some(*icon) {
                Cell::On
            } else if d.hover == Some(*tip) {
                Cell::Hover
            } else {
                Cell::Rest
            };
            cell(p, pal, r, icon, st);
            cells.push((r, *tip));
            x += CELL_W;
        }
    }
    divider(p, pal, x + 4.0, cy);
    x += 9.0;
    for (icon, tip) in DELIVER {
        let r = Rect::new(x, tools_y + 4.0, CELL_W, CELL_W);
        cell(p, pal, r, icon, if d.hover == Some(tip) { Cell::Hover } else { Cell::Rest });
        cells.push((r, tip));
        x += CELL_W;
    }
    x += 6.0;
    let copy = Rect::new(x, cy - button::HEIGHT / 2.0, copy_w, button::HEIGHT);
    let look = button::Look { hovered: d.hover == Some("Copy · Enter"), ..Default::default() };
    button::draw_with_icon(p, pal, copy, Some(glyph::COPY), "Copy", Kind::Primary, look);
    cells.push((copy, "Copy · Enter"));
    x += copy_w + 6.0;
    for (icon, tip) in TAIL {
        let r = Rect::new(x, tools_y + 4.0, CELL_W, CELL_W);
        cell(p, pal, r, icon, if d.hover == Some(tip) { Cell::Hover } else { Cell::Rest });
        cells.push((r, tip));
        x += CELL_W;
    }
    DockOut { rect, side, cells }
}

/// The options row: the tool's name, colours, widths, ends; the selected object's arranging
/// buttons at the right.
fn options(p: &mut Painter, pal: &Palette, r: Rect, name: &str, object: bool) {
    const C: f32 = 30.0;
    let cy = r.cy();
    let mut x = r.x + 14.0;
    let name_w = p.measure(Face::Ui, T_META, name);
    p.text(Face::Ui, T_META, x, cy, name, pal.muted, name_w + 2.0);
    x += name_w + 10.0;
    for (i, c) in SWATCHES.iter().enumerate() {
        let sx = x + 13.0;
        if i == 0 {
            p.ring(sx, cy, 11.0, 1.5, pal.accent, 1.0);
        }
        dot(p, sx, cy, 8.0, *c);
        if (*c == WHITE && !pal.dark) || (*c == rgb(0x15171A) && pal.dark) {
            p.ring(sx, cy, 7.5, 1.0, pal.popup_line, 1.0);
        }
        x += 26.0;
    }
    p.icon(glyph::PLUS, 14.0, x + 13.0, cy, pal.muted);
    x += 26.0;
    divider(p, pal, x + 4.0, cy);
    x += 9.0;
    for (i, t) in [2.0_f32, 4.0, 6.0, 9.0].iter().enumerate() {
        let c = Rect::new(x, cy - 15.0, C, 30.0);
        if i == 1 {
            p.rbox(c, 6.0, tint(pal, pal.popup));
        }
        let ink = if i == 1 { pal.accent } else { pal.text };
        p.rbox(Rect::new(c.x + 7.0, cy - t / 2.0, 16.0, *t), t / 2.0, ink);
        x += C;
    }
    divider(p, pal, x + 4.0, cy);
    x += 9.0;
    for i in 0..3 {
        let c = Rect::new(x, cy - 15.0, C, 30.0);
        if i == 0 {
            p.rbox(c, 6.0, tint(pal, pal.popup));
        }
        let ink = if i == 0 { pal.accent } else { pal.text };
        let (a, b) = (c.x + 7.0, c.right() - 7.0);
        p.stroke_path(&Path::new().move_to(a, cy).line_to(b, cy), 1.5, ink, 1.0);
        if i < 2 {
            p.stroke_path(&Path::new().move_to(b - 4.0, cy - 4.0).line_to(b, cy).line_to(b - 4.0, cy + 4.0), 1.5, ink, 1.0);
        }
        if i == 1 {
            p.stroke_path(&Path::new().move_to(a + 4.0, cy - 4.0).line_to(a, cy).line_to(a + 4.0, cy + 4.0), 1.5, ink, 1.0);
        }
        x += C;
    }
    let mut x = r.right() - 6.0 - 4.0 * C;
    for icon in [icons::DUPLICATE, icons::BACKWARD, icons::FORWARD, glyph::DELETE] {
        p.icon(icon, 16.0, x + C / 2.0, cy, if object { pal.text } else { pal.faint });
        x += C;
    }
}

/// The size plate of a selection: over its top left corner.
pub fn size_tag(p: &mut Painter, sel: Rect, text: &str) -> Rect {
    tag_over(p, sel, &[Bit::T(text)])
}

/// A selection with its frame, handles and size.
pub fn selection(p: &mut Painter, sel: Rect, size: &str) {
    dim(p, Some(sel));
    frame(p, sel, 1.0, FRAME);
    handles(p, sel, FRAME);
    size_tag(p, sel, size);
}

fn sub(c: Rect, x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(c.x + x, c.y + y, w, h)
}

/// The selection every "after" screen uses: the figures and the chart of the web page.
fn web_sel(c: Rect) -> Rect {
    sub(c, 16.0, 96.0, 780.0, 352.0)
}

// ---- a. Aiming ---------------------------------------------------------------------------------

/// Aiming: the frozen desktop dimmed, the part under the pointer bright and outlined, the
/// crosshair and the loupe, the mode bar.
pub fn aim(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    // The part under the pointer: the chart's card.
    let part = sub(d.content, 24.0, 206.0, 528.0, 232.0);
    dim(p, Some(part));
    frame(p, part, 2.0, FRAME);
    tag_over(p, part, &[Bit::T("Orders by day"), Bit::Soft("528 × 232")]);
    let (px, py) = (d.content.x + 435.0, d.content.y + 271.0);
    crosshair(p, px, py);
    let bar = rgb(0x5B5BD6);
    // The loupe goes to the side with room: here up and to the left, off the part aimed at.
    loupe(
        p,
        px + 22.0,
        py + 22.0,
        |i, j| {
            if j == 2 {
                rgb(0xE9ECF0)
            } else if i >= 4 && j >= 4 {
                if i == 4 || j == 4 { mix(WHITE, bar, 0.72) } else { bar }
            } else {
                WHITE
            }
        },
        "#5B5BD6",
        "983, 421",
    );
    mode_bar(p, pal, &ModeBar::default());
}

/// Window mode (`W` takes the window at once; the bar's Window makes every hover a whole
/// window): the window bright and outlined, named by its program.
pub fn aim_window(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    dim(p, Some(d.window));
    frame(p, d.window, 2.0, FRAME);
    tag_over(p, d.window, &[Bit::T("Fennel"), Bit::Soft("812 × 492")]);
    let m = mode_bar(p, pal, &ModeBar { mode: Mode::Window, hover: Some(2), ..Default::default() });
    Bubble::tip(p, "Whole screen · F", m.cells[2], W, H).draw(p, pal);
    arrow_pointer(p, m.cells[2].cx() + 2.0, m.cells[2].cy() + 4.0);
}

/// Dragging a rectangle: only the frame, the size at the pointer and the edge it snapped to.
pub fn aim_drag(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    let sel = sub(d.content, 24.0, 112.0, 528.0, 326.0);
    dim(p, Some(sel));
    // The edges it snapped to (the chart card's right and bottom), drawn past the corner.
    for (r, a) in [(Rect::new(sel.right(), sel.y - 40.0, 1.0, sel.h + 80.0), 0.9), (Rect::new(sel.x - 40.0, sel.bottom(), sel.w + 80.0, 1.0), 0.9)] {
        p.fill_a(r, FRAME, a * 0.55);
    }
    frame(p, sel, 1.0, FRAME);
    let (px, py) = (sel.right(), sel.bottom());
    crosshair(p, px, py);
    tag(p, px + 14.0, py + 14.0, &[Bit::T("528 × 326")]);
    let _ = pal;
}

// ---- b. After the selection --------------------------------------------------------------------

/// The selection at rest: frame, handles, size and the dock in one row.
pub fn selected(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    let sel = web_sel(d.content);
    selection(p, sel, "780 × 352");
    dock(p, pal, sel, WORK, &DockSpec::default());
}

fn drawn(p: &mut Painter, pal: &Palette, sel: Rect, content: Rect, selected: bool) {
    // An arrow to Friday's bar and a frame round the refunds: what somebody would mark here.
    let (rx, ry, rw, rh) = web_at::REFUNDS;
    let r = Rect::new(content.x + content.w * rx, content.y + content.h * ry, content.w * rw, content.h * rh).inset(-4.0);
    let path = Path::polygon(&[(r.x, r.y), (r.right(), r.y), (r.right(), r.bottom()), (r.x, r.bottom())]);
    p.stroke_path(&path, 3.0, RED, 1.0);
    let to = (content.x + content.w * web_at::DIP.0, content.y + content.h * (web_at::DIP.1 - 0.02));
    let from = (to.0 - 84.0, to.1 - 70.0);
    crate::kit::arrow(p, from, to, 3.5, RED);
    if selected {
        editor::handle(p, pal, from.0, from.1);
        editor::handle(p, pal, to.0, to.1);
    }
    let _ = sel;
}

/// A tool chosen: its options open under the tools, the arrow just drawn is selected, and the
/// pointer is on Copy.
pub fn selected_tool(p: &mut Painter, cx: &Cx) {
    selected_tool_in(p, cx, cx.pal.dark);
}

fn selected_tool_in(p: &mut Painter, cx: &Cx, desk_dark: bool) {
    let pal = cx.pal;
    let d = desk(p, cx, desk_dark, Front::Web, None);
    let sel = web_sel(d.content);
    selection(p, sel, "780 × 352");
    drawn(p, pal, sel, d.content, true);
    let tip = "Copy · Enter";
    let out = dock(p, pal, sel, WORK, &DockSpec { tool: Some(icons::ARROW), options: Some("Arrow"), object: true, hover: Some(tip), undo: true });
    if let Some((r, _)) = out.cells.iter().find(|c| c.1 == tip) {
        Bubble::tip(p, tip, Rect::new(r.x, r.y - 62.0, r.w, r.h), W, H).draw(p, pal);
        arrow_pointer(p, r.cx() + 6.0, r.cy() + 2.0);
    }
}

/// The user's theme and the desktop's are not the same thing: light panels over a dark desktop
/// (in the light picture) and dark panels over a light one.
pub fn selected_cross(p: &mut Painter, cx: &Cx) {
    selected_tool_in(p, cx, !cx.pal.dark);
}

/// A selection that reaches the bottom of the work area: the dock goes over it, and there the
/// options are above the tools.
pub fn selected_low(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    let sel = Rect::new(d.content.x + 16.0, d.content.y + 200.0, 780.0, WORK.bottom() - 24.0 - (d.content.y + 200.0));
    selection(p, sel, "780 × 392");
    dock(p, pal, sel, WORK, &DockSpec { tool: Some(icons::RECT), options: Some("Rectangle"), undo: false, ..Default::default() });
}

/// A selection of a few pixels at the display's edge: the dock is as wide as ever, pushed in
/// from the edge; the handles keep to the corners.
pub fn selected_tiny(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    // The page's round "MO" mark at the content's top right.
    let sel = sub(d.content, 760.0, 10.0, 36.0, 36.0);
    selection(p, sel, "36 × 36");
    dock(p, pal, sel, WORK, &DockSpec::default());
}

/// The whole display selected (`F`): no dimming, the frame inside the display's edge, and the
/// dock inside the selection over the taskbar.
pub fn selected_screen(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Web, None);
    border(p, FULL.inset(2.0), 2.0, FRAME, 1.0);
    border(p, FULL.inset(3.0), 1.0, BLACK, 0.38);
    tag(p, 14.0, 14.0, &[Bit::T("1440 × 810"), Bit::Soft("Display 1")]);
    dock(p, pal, FULL, WORK, &DockSpec::default());
}

// ---- c. Text on the overlay --------------------------------------------------------------------

fn text_bar(p: &mut Painter, pal: &Palette, sel: Rect, redacted: bool) -> Rect {
    let copy_w = button::width_with_icon(p, "Copy text", Kind::Primary);
    let redact_w = button::width_with_icon(p, "Redact 3", Kind::Secondary);
    let info = if redacted { "94 words · English" } else { "94 words · English" };
    let info_w = p.measure(Face::Ui, T_META, info);
    let warn = "3 look sensitive";
    let warn_w = p.measure(Face::Ui, T_BODY, warn);
    let w = 4.0 + CELL_W + 6.0 + p.measure(Face::Semibold, T_BODY, "Text") + 10.0 + info_w + 14.0 + 9.0 + 16.0 + warn_w + 10.0 + redact_w + 9.0 + 6.0 + copy_w + 6.0 + CELL_W + 4.0;
    let x = (sel.cx() - w / 2.0).round().clamp(8.0, W - 8.0 - w);
    let rect = Rect::new(x, sel.bottom() + GAP, w, DOCK_H);
    panel(p, pal, rect, R_DOCK);
    let cy = rect.cy();
    let mut x = rect.x + 4.0;
    cell(p, pal, Rect::new(x, rect.y + 4.0, CELL_W, CELL_W), glyph::BACK, Cell::Rest);
    x += CELL_W + 6.0;
    x += p.text(Face::Semibold, T_BODY, x, cy, "Text", pal.text, 60.0) + 10.0;
    x += p.text(Face::Ui, T_META, x, cy, info, pal.muted, 200.0) + 14.0;
    divider(p, pal, x, cy);
    x += 9.0;
    dot(p, x + 4.0, cy, 4.0, AMBER);
    x += 16.0;
    x += p.text(Face::Ui, T_BODY, x, cy, warn, pal.text, 200.0) + 10.0;
    let b = Rect::new(x, cy - button::HEIGHT / 2.0, redact_w, button::HEIGHT);
    button::draw_with_icon(p, pal, b, Some(icons::REDACT), "Redact 3", Kind::Secondary, button::Look::default());
    x += redact_w + 9.0;
    divider(p, pal, x - 5.0, cy);
    x += 6.0;
    let b = Rect::new(x, cy - button::HEIGHT / 2.0, copy_w, button::HEIGHT);
    button::draw_with_icon(p, pal, b, Some(glyph::COPY), "Copy text", Kind::Primary, button::Look::default());
    x += copy_w + 6.0;
    cell(p, pal, Rect::new(x, rect.y + 4.0, CELL_W, CELL_W), glyph::CLOSE, Cell::Rest);
    rect
}

/// Text on the overlay: the words can be selected, what looks sensitive is outlined in amber,
/// the code is outlined and shows what it holds. The dock's place is taken by the text bar.
pub fn text(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Invoice, None);
    let sel = d.content;
    selection(p, sel, "440 × 576");
    // Sensitive: an amber wash and outline over each piece.
    for (x, y, w) in [invoice_at::IBAN, invoice_at::MAIL, invoice_at::PHONE] {
        let r = sub(sel, x - 3.0, y - 9.0, w + 6.0, 18.0);
        p.rbox_a(r, 3.0, AMBER, 0.26);
        p.outline(r, 3.0, AMBER_DEEP);
    }
    // Selected words: the two "billed to" lines.
    for (x, y, w) in invoice_at::BILLED {
        p.fill_a(sub(sel, x - 1.0, y - 9.0, w + 2.0, 18.0), rgb(0x2F7BF6), 0.34);
    }
    let last = invoice_at::BILLED[1];
    ibeam(p, sel.x + last.0 + last.2 + 3.0, sel.y + last.1);
    // The code: outlined, its content on a card beside it.
    let (qx, qy, qs) = invoice_at::QR;
    let qr = sub(sel, qx - 3.0, qy - 3.0, qs + 6.0, qs + 6.0);
    frame(p, qr, 2.0, FRAME);
    let card = Rect::new(qr.right() + 12.0, qr.y - 6.0, 292.0, 122.0);
    panel(p, pal, card, R_CARD);
    p.icon(I_QR, 16.0, card.x + 20.0, card.y + 20.0, pal.muted);
    p.text(Face::Semibold, T_BODY, card.x + 36.0, card.y + 20.0, "Link in the QR code", pal.text, 200.0);
    // The whole address, the host marked: nothing is opened unseen.
    let tx = card.x + 14.0;
    let a = p.text(Face::Mono, T_META, tx, card.y + 46.0, "https://", pal.muted, 80.0);
    p.text(Face::Mono, T_META, tx + a, card.y + 46.0, "pay.cinder-rye.example", pal.text, 220.0);
    p.text(Face::Mono, T_META, tx, card.y + 64.0, "/i/2041?ref=qr", pal.muted, card.w - 28.0);
    let by = card.bottom() - 12.0 - button::HEIGHT / 2.0;
    let open = btn_right(p, pal, card.right() - 12.0, by, None, "Open", Kind::Secondary, St::Rest);
    btn_right(p, pal, open.x - 8.0, by, Some(glyph::COPY), "Copy", Kind::Secondary, St::Rest);
    text_bar(p, pal, sel, false);
}

// ---- d. Freeform -------------------------------------------------------------------------------

fn lasso_points(c: Rect) -> Vec<(f32, f32)> {
    // Round the chart's columns, drawn by hand: a little uneven.
    let raw = [
        (60.0, 250.0), (120.0, 228.0), (210.0, 222.0), (300.0, 214.0), (390.0, 190.0), (470.0, 196.0), (520.0, 232.0), (538.0, 300.0),
        (530.0, 372.0), (500.0, 420.0), (410.0, 432.0), (300.0, 436.0), (190.0, 434.0), (96.0, 428.0), (46.0, 398.0), (34.0, 330.0), (40.0, 280.0),
    ];
    raw.iter().map(|(x, y)| (c.x + x, c.y + y)).collect()
}

fn smooth(points: &[(f32, f32)], closed: bool) -> Path {
    let n = points.len();
    let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    let start = if closed { mid(points[n - 1], points[0]) } else { points[0] };
    let mut path = Path::new().move_to(start.0, start.1);
    let last = if closed { n } else { n - 1 };
    for i in 0..last {
        let a = points[i];
        let b = points[(i + 1) % n];
        let m = mid(a, b);
        path = path.quad_to(a.0, a.1, m.0, m.1);
    }
    if closed { path.close() } else { path }
}

/// Freeform, while the outline is being drawn: the line so far, and a dashed line back to where
/// it started.
pub fn freeform_draw(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    dim(p, None);
    let pts = lasso_points(d.content);
    let part = &pts[..12];
    let path = smooth(part, false);
    p.stroke_path(&path, 4.0, BLACK, 0.35);
    p.stroke_path(&path, 2.0, FRAME, 1.0);
    let (end, start) = (part[part.len() - 1], part[0]);
    p.stroke_path_dashed(&Path::new().move_to(end.0, end.1).line_to(start.0, start.1), 1.5, 5.0, 4.0, WHITE, 0.85);
    dot(p, start.0, start.1, 4.0, WHITE);
    dot(p, start.0, start.1, 2.5, FRAME);
    crosshair_small(p, end.0, end.1);
    tag(p, end.0 + 14.0, end.1 + 14.0, &[Bit::T("478 × 246")]);
    mode_bar(p, pal, &ModeBar { mode: Mode::Freeform, ..Default::default() });
}

fn crosshair_small(p: &mut Painter, x: f32, y: f32) {
    for (w, c) in [(3.0, BLACK), (1.0, WHITE)] {
        p.fill_a(Rect::new(x - 9.0, y - w / 2.0, 18.0, w), c, if w > 1.0 { 0.5 } else { 1.0 });
        p.fill_a(Rect::new(x - w / 2.0, y - 9.0, w, 18.0), c, if w > 1.0 { 0.5 } else { 1.0 });
    }
}

/// Freeform, finished: the inside bright, the outline as the frame, the box it will be saved as
/// in a thin dashed line with the handles, and the dock.
pub fn freeform(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    let pts = lasso_points(d.content);
    let shape = smooth(&pts, true);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (x, y) in &pts {
        x0 = x0.min(*x);
        y0 = y0.min(*y);
        x1 = x1.max(*x);
        y1 = y1.max(*y);
    }
    let bbox = Rect::new(x0.floor() + 2.0, y0.floor() + 3.0, (x1 - x0).ceil() - 4.0, (y1 - y0).ceil() - 4.0);
    dim_ring(p, &pts);
    p.stroke_path(&shape, 4.0, BLACK, 0.35);
    p.stroke_path(&shape, 2.0, FRAME, 1.0);
    let o = bbox.inset(-0.5);
    let boxp = Path::polygon(&[(o.x, o.y), (o.right(), o.y), (o.right(), o.bottom()), (o.x, o.bottom())]);
    p.stroke_path_dashed(&boxp, 1.0, 4.0, 4.0, WHITE, 0.8);
    for (x, y) in [(o.x, o.y), (o.right(), o.y), (o.x, o.bottom()), (o.right(), o.bottom())] {
        handle(p, x, y, 5.0, FRAME);
    }
    tag_over(p, bbox, &[Bit::T("500 × 220"), Bit::Soft("outside transparent")]);
    dock(p, pal, bbox, WORK, &DockSpec::default());
}

/// The dimming with a freeform hole: scan lines, each dimmed outside the polygon's spans.
fn dim_ring(p: &mut Painter, pts: &[(f32, f32)]) {
    // A fine polygon of the smoothed outline.
    let n = pts.len();
    let mut poly = Vec::new();
    let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    for i in 0..n {
        let (a, b, c) = (mid(pts[(i + n - 1) % n], pts[i]), pts[i], mid(pts[i], pts[(i + 1) % n]));
        for k in 0..12 {
            let t = k as f32 / 12.0;
            let u = 1.0 - t;
            poly.push((u * u * a.0 + 2.0 * u * t * b.0 + t * t * c.0, u * u * a.1 + 2.0 * u * t * b.1 + t * t * c.1));
        }
    }
    let step = 0.5;
    let mut y = 0.0;
    while y < H {
        let yc = y + step / 2.0;
        let mut xs: Vec<f32> = Vec::new();
        for i in 0..poly.len() {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            if (a.1 <= yc && b.1 > yc) || (b.1 <= yc && a.1 > yc) {
                xs.push(a.0 + (yc - a.1) / (b.1 - a.1) * (b.0 - a.0));
            }
        }
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mut from = 0.0;
        for pair in xs.chunks(2) {
            if pair.len() == 2 {
                p.fill_a(Rect::new(from, y, pair[0] - from, step), BLACK, DIM);
                from = pair[1];
            }
        }
        p.fill_a(Rect::new(from, y, W - from, step), BLACK, DIM);
        y += step;
    }
}

// ---- e. Size and aspect presets ----------------------------------------------------------------

/// The Size menu of the mode bar: the presets kept in Settings, each with its number key.
pub fn presets(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Web, None);
    dim(p, None);
    let m = mode_bar(p, pal, &ModeBar { size_open: true, ..Default::default() });
    let items = vec![
        Item::new(1u32, "Any size").checked(true).sep(),
        Item::new(2, "1280 × 720").hint("1"),
        Item::new(3, "1920 × 1080").hint("2"),
        Item::new(4, "800 × 600").hint("3"),
        Item::new(5, "16 : 9").hint("4").sep(),
        Item::new(6, "4 : 3").hint("5"),
        Item::new(7, "1 : 1").hint("6"),
        Item::new(8, "Last region").hint("L").icon(glyph::RECENT).sep(),
        Item::new(9, "Edit sizes…").icon(glyph::GEAR).sep(),
    ];
    let mut menu = Menu::new(items, m.size.x, m.rect.bottom() + 6.0, false);
    menu.place(p, W, H);
    menu.highlight(3);
    menu.draw(p, pal, W, H);
}

/// A fixed size chosen: its frame hangs on the pointer until a click places it.
pub fn preset_place(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Web, None);
    let (px, py) = (836.0, 420.0);
    let sel = Rect::new(px - 400.0, py - 300.0, 800.0, 600.0);
    dim(p, Some(sel));
    frame(p, sel, 1.0, FRAME);
    // Centre marks: the pointer holds the frame by its middle.
    crosshair_small(p, px, py);
    tag_over(p, sel, &[Bit::T("800 × 600"), Bit::Soft("Click to place")]);
    mode_bar(p, pal, &ModeBar { size: Some("800 × 600"), ..Default::default() });
}

// ---- f. Delay ----------------------------------------------------------------------------------

/// The countdown pill: a ring that empties, the seconds left, what will happen.
pub fn countdown_pill(p: &mut Painter, right: f32, y: f32, left: u32, of: u32, what: &str, c: Rgb) -> Rect {
    let tw = p.measure(Face::Semibold, T_BODY, what);
    let hint = "Esc cancels";
    let hw = p.measure(Face::Ui, T_META, hint);
    let w = 8.0 + 28.0 + 10.0 + tw + 12.0 + hw + 16.0;
    let r = Rect::new(right - w, y, w, 40.0);
    p.soft_shadow(r, 20.0, &[mdshared_ui::gfx::Shade::new(0.0, 6.0, 18.0, 0.4)], 1.0);
    tag_ground(p, r, 20.0);
    let (cx, cy) = (r.x + 8.0 + 14.0, r.cy());
    p.ring(cx, cy, 12.0, 2.5, WHITE, 0.18);
    p.arc(cx, cy, 12.0, 2.5, 0.0, left as f32 / of as f32, c, 1.0);
    p.text_center(Face::Semibold, T_BODY, Rect::new(cx - 14.0, cy - 14.0, 28.0, 28.0), &left.to_string(), WHITE);
    let x = r.x + 46.0;
    p.text(Face::Semibold, T_BODY, x, cy, what, WHITE, tw + 2.0);
    p.text(Face::Ui, T_META, x + tw + 12.0, cy, hint, rgb(0xB9BEC6), hw + 2.0);
    r
}

/// The delay: the desktop stays live and nothing covers it but the pill in the corner, so a menu
/// can be opened before the picture is taken.
pub fn delay(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    // A menu of the program underneath, opened during the wait: the reason for a delay.
    let dpal = palette(pal.dark);
    let items = vec![
        Item::new(1u32, "Last 7 days").checked(true),
        Item::new(2, "Last 30 days"),
        Item::new(3, "This quarter"),
        Item::new(4, "Custom range…").sep(),
    ];
    let at = (d.content.x + 618.0, d.content.y + 100.0);
    let mut menu = Menu::new(items, at.0, at.1, false);
    menu.place(p, W, H);
    menu.highlight(1);
    menu.draw(p, &dpal, W, H);
    arrow_pointer(p, at.0 + 60.0, at.1 + 52.0);
    countdown_pill(p, W - 16.0, 16.0, 2, 3, "Screenshot in 2 s", FRAME);
}

// ---- g. Scrolling capture ----------------------------------------------------------------------

pub const STRIP_W: f32 = 92.0;

/// The strip beside the region: the picture so far, growing downward, at a fixed width. `got`
/// is how much of the page (in its own pixels) is joined; `view` where the window is now.
fn scroll_strip(p: &mut Painter, cx: &Cx, pal: &Palette, sel: Rect, got: f32, view: (f32, f32), trouble: Option<f32>, done: bool) -> Rect {
    let scale = STRIP_W / 400.0;
    let max_h = sel.h;
    let h = (got * scale).min(max_h);
    // When the picture outgrows the strip it scrolls with the newest part in view.
    let off = (got * scale - h).max(0.0);
    let r = Rect::new(sel.right() + 14.0, sel.y, STRIP_W, h);
    let whole = Rect::new(r.x - 4.0, r.y - 4.0, r.w + 8.0, max_h + 8.0);
    panel(p, pal, whole, R_CARD);
    p.rbox(Rect::new(whole.x, whole.y, whole.w, whole.h), R_CARD, stage(pal));
    let old = p.clip(r);
    cx.shots.draw(p, 7, Rect::new(r.x, r.y - off, STRIP_W, 1480.0 * scale), 0.0);
    p.restore(old);
    if !done && trouble.is_none() {
        // Where the window is now.
        let v = Rect::new(r.x, r.y - off + view.0 * scale, STRIP_W, (view.1 - view.0) * scale);
        p.fill_a(v, pal.accent, 0.12);
        border(p, v.inset(1.0), 1.5, pal.accent, 1.0);
    }
    if let Some(t) = trouble {
        // The last line that was joined: the page has to come back to it.
        let y = r.y - off + t * scale;
        p.fill(Rect::new(r.x - 4.0, y - 1.0, STRIP_W + 8.0, 2.0), AMBER);
        p.text_center(Face::Ui, T_MICRO, Rect::new(r.x, y + 8.0, STRIP_W, 14.0), "joined to here", pal.muted);
    }
    whole
}

fn scroll_bar(p: &mut Painter, pal: &Palette, sel: Rect, size: &str, trouble: bool) {
    let done_w = button::width(p, "Done", Kind::Primary);
    let title = if trouble { "Lost the place" } else { "Scrolling capture" };
    let note = if trouble { "Scroll back up a little" } else { size };
    let tw = p.measure(Face::Semibold, T_BODY, title);
    let nw = p.measure(Face::Ui, T_META, note);
    let w = 14.0 + 16.0 + 8.0 + tw + 10.0 + nw + 16.0 + done_w + 6.0 + CELL_W + 4.0;
    let total = sel.w + 14.0 + STRIP_W;
    let x = (sel.x + total / 2.0 - w / 2.0).round();
    let rect = Rect::new(x, sel.bottom() + GAP + 2.0, w, DOCK_H);
    panel(p, pal, rect, R_DOCK);
    let cy = rect.cy();
    let mut x = rect.x + 14.0;
    if trouble {
        p.icon(glyph::WARN, 16.0, x + 8.0, cy, AMBER_DEEP);
    } else {
        p.icon(I_SCROLL, 16.0, x + 8.0, cy, pal.accent);
    }
    x += 24.0;
    x += p.text(Face::Semibold, T_BODY, x, cy, title, pal.text, 200.0) + 10.0;
    x += p.text(Face::Ui, T_META, x, cy, note, pal.muted, 240.0) + 16.0;
    let b = Rect::new(x, cy - button::HEIGHT / 2.0, done_w, button::HEIGHT);
    button::draw(p, pal, b, "Done", Kind::Primary, button::Look::default());
    x += done_w + 6.0;
    cell(p, pal, Rect::new(x, rect.y + 4.0, CELL_W, CELL_W), glyph::CLOSE, Cell::Rest);
}

fn scrolling_at(p: &mut Painter, cx: &Cx, by: f32, got: f32, trouble: bool) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Article, None);
    let sel = d.content;
    article(p, cx, sel, by);
    // The desktop is live: no dimming. The frame is the selection's, two thick, as a recording's.
    let c = if trouble { AMBER } else { FRAME };
    frame(p, sel, 2.0, c);
    tag_over(p, sel, &[Bit::Icon(I_SCROLL, WHITE), Bit::T(if trouble { "400 × 1,020" } else { "400 × 1,180" })]);
    scroll_strip(p, cx, pal, sel, got, (by, by + sel.h), if trouble { Some(got) } else { None }, false);
    scroll_bar(p, pal, sel, "Scroll the page · Enter when done", trouble);
}

/// A scrolling capture under way: the user scrolls, the strip grows.
pub fn scrolling(p: &mut Painter, cx: &Cx) {
    scrolling_at(p, cx, 580.0, 1180.0, false);
}

/// The frames stopped overlapping (scrolled too fast, or the page changed): the frame and the
/// strip's mark turn amber and the bar says what to do.
pub fn scrolling_trouble(p: &mut Painter, cx: &Cx) {
    scrolling_at(p, cx, 860.0, 1020.0, true);
}

/// Finished: the joined picture is too tall to mark up in place, so the dock is delivery only.
pub fn scrolling_done(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Article, None);
    let sel = d.content;
    article(p, cx, sel, 880.0);
    dim(p, None);
    // The whole picture, fitted to the work area, where the region was.
    let h = WORK.h - 32.0 - DOCK_H - GAP - 30.0;
    let w = h * 400.0 / 1480.0;
    let pic = Rect::new((sel.cx() - w / 2.0).round(), 46.0, w.round(), h);
    lift(p, pal, pic);
    cx.shots.draw(p, 7, pic, 0.0);
    frame(p, pic, 1.0, FRAME);
    tag_over(p, pic, &[Bit::Icon(I_SCROLL, WHITE), Bit::T("400 × 1,480")]);
    // Delivery only.
    let copy_w = button::width_with_icon(p, "Copy", Kind::Primary);
    let edit_w = button::width_with_icon(p, "Edit", Kind::Subtle);
    let dw = 4.0 + edit_w + 4.0 + 2.0 * CELL_W + 6.0 + copy_w + 6.0 + 2.0 * CELL_W + 4.0;
    let rect = Rect::new((pic.cx() - dw / 2.0).round(), pic.bottom() + GAP, dw, DOCK_H);
    panel(p, pal, rect, R_DOCK);
    let cy = rect.cy();
    let mut x = rect.x + 4.0;
    button::draw_with_icon(p, pal, Rect::new(x, cy - 16.0, edit_w, 32.0), Some(glyph::EDIT), "Edit", Kind::Subtle, button::Look::default());
    x += edit_w + 4.0;
    for icon in [I_TEXT_SCAN, glyph::SAVE] {
        cell(p, pal, Rect::new(x, rect.y + 4.0, CELL_W, CELL_W), icon, Cell::Rest);
        x += CELL_W;
    }
    x += 6.0;
    button::draw_with_icon(p, pal, Rect::new(x, cy - 16.0, copy_w, 32.0), Some(glyph::COPY), "Copy", Kind::Primary, button::Look::default());
    x += copy_w + 6.0;
    for icon in [glyph::MORE, glyph::CLOSE] {
        cell(p, pal, Rect::new(x, rect.y + 4.0, CELL_W, CELL_W), icon, Cell::Rest);
        x += CELL_W;
    }
}
