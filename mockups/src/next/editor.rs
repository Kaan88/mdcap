//! The editor: a capture on the stage, the command bar over it, the tool dock under it.

use mdcap_draw::icons;
use mdshared_ui::controls::button::Kind;
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, mix, rgb};
use mdshared_ui::glyph;
use mdshared_ui::theme::Palette;

use super::content::{ENTRIES, WEB, web_at};
use super::ds::*;
use super::shell::{self, I_TEXT_SCAN, Title};
use crate::kit;

/// Below this width the strip gives its room to the stage and a Back button takes its place.
pub const STRIP_FROM: f32 = 720.0;

/// What the command bar's right end holds.
#[derive(Clone, Copy, PartialEq)]
pub enum Deliver {
    Ready,
    /// Copy and Save as cannot be used (a view-only capture).
    Locked,
}

pub struct Bar<'a> {
    pub title: &'a str,
    pub meta: String,
    pub state: &'a str,
    pub starred: bool,
    pub text_on: bool,
    pub deliver: Deliver,
    pub more_open: bool,
    /// The capture shown (its small copy is the drag-out chip).
    pub shot: usize,
}

pub struct BarRects {
    pub more: Rect,
    pub text: Rect,
}

/// The meta line of a capture: program, when, size.
pub fn meta(i: usize, w: f32) -> String {
    let e = &ENTRIES[i];
    let day = super::content::DAYS[e.day].0;
    if w < 760.0 {
        format!("{} · {}", e.app, e.time)
    } else {
        format!("{} · {} {} · {}", e.app, day, e.time, e.pixels())
    }
}

/// The command bar of a capture: what it is at the left, what can be done with it at the right.
/// One primary button: Copy.
pub fn command_bar(p: &mut Painter, cx: &Cx, card: Rect, bar: &Bar) -> BarRects {
    let pal = cx.pal;
    let cy = card.y + BAR_H / 2.0;
    let wide = card.w >= 760.0;
    let mut right = card.right() - S3;
    let more = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
    icon_btn(p, pal, more, glyph::MORE, if bar.more_open { St::Open } else { St::Rest });
    right = more.x - S1;
    let off = if bar.deliver == Deliver::Locked { St::Off } else { St::Rest };
    // In text mode the words are what leaves: "Copy text" in the text bar is the primary then.
    let lead = if bar.text_on { Kind::Secondary } else { Kind::Primary };
    let copy = btn_right(p, pal, right, cy, Some(glyph::COPY), "Copy", lead, off);
    right = copy.x - S2;
    if wide {
        let save = btn_right(p, pal, right, cy, Some(glyph::SAVE_AS), "Save as…", Kind::Secondary, off);
        right = save.x - S1;
    } else {
        let save = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
        icon_btn(p, pal, save, glyph::SAVE_AS, off);
        right = save.x - S1;
    }
    let drag = drag_chip(p, cx, right - S1, cy, bar.shot, card_of(pal), false, off);
    right = drag.x - S3;
    vline(p, pal.line, right, cy - 10.0, 20.0);
    right -= S2;
    let text = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
    if bar.text_on {
        icon_on(p, pal, text, I_TEXT_SCAN, card_of(pal));
    } else {
        icon_btn(p, pal, text, I_TEXT_SCAN, St::Rest);
    }
    right = text.x;
    let star_r = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
    if bar.starred {
        star(p, star_r.cx(), star_r.cy(), AMBER);
    } else {
        icon_btn(p, pal, star_r, shell::I_STAR, St::Rest);
    }
    right = star_r.x - S3;

    // What it is. Under 720 the strip is gone and Back leads to the library.
    let mut x = card.x + S4;
    if cx.w < STRIP_FROM {
        let back = Rect::new(card.x + S2, cy - 16.0, 32.0, 32.0);
        icon_btn(p, pal, back, glyph::BACK, St::Rest);
        x = back.right() + S2;
    }
    let room = right - x;
    p.text(Face::Semibold, T_STRONG, x, cy - 8.0, bar.title, pal.text, room);
    let mw = p.text(Face::Ui, T_META, x, cy + 10.0, &bar.meta, pal.muted, room);
    if !bar.state.is_empty() && mw + 80.0 < room {
        p.text(Face::Ui, T_META, x + mw, cy + 10.0, &format!(" · {}", bar.state), pal.muted, room - mw);
    }
    hline(p, pal.line, card.x + 1.0, card.y + BAR_H, card.w);
    BarRects { more, text }
}

fn card_of(pal: &Palette) -> Rgb {
    card(pal)
}

/// The stage under the command bar. Returns its rectangle.
pub fn stage_rect(card: Rect) -> Rect {
    Rect::new(card.x + 1.0, card.y + BAR_H + 1.0, card.w - 1.0, card.h - BAR_H - 1.0)
}

/// How much of the stage's bottom the dock keeps free of the fitted picture: the dock and the
/// options over it in a window 600 high or more, the dock alone in a shorter one.
pub fn dock_room(h: f32) -> f32 {
    if h >= 600.0 { 116.0 } else { 72.0 }
}

/// The rectangle of a picture of `aspect` fitted in the stage, never over `max_w` wide.
pub fn fit(stage: Rect, aspect: f32, max_w: f32, bottom: f32) -> Rect {
    let (aw, ah) = (stage.w - 2.0 * S6, stage.h - S6 - bottom);
    let mut w = aw.min(max_w);
    let mut h = w / aspect;
    if h > ah {
        h = ah;
        w = h * aspect;
    }
    Rect::new((stage.x + (stage.w - w) / 2.0).round(), (stage.y + S6 + (ah - h) / 2.0).round(), w.round(), h.round())
}

// ---- The dock ----------------------------------------------------------------------------------

pub const DOCK_H: f32 = 44.0;
/// The zoom control's width: two icons and the percentage.
pub const ZOOM_W: f32 = 100.0;
pub const CELL: f32 = 36.0;
/// The options row over the tools, in the same panel.
pub const OPTIONS_H: f32 = 40.0;

#[derive(Clone, Copy, PartialEq)]
pub enum Tool {
    Select,
    Arrow,
    Redact,
    None,
}

type Group = &'static [(&'static str, &'static str)];

const G_SELECT: Group = &[(icons::SELECT, "Select · V"), (icons::CROP, "Crop · K")];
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
    (icons::REDACT, "Redact · X"),
    (icons::SPOTLIGHT, "Spotlight · G"),
    (icons::MAGNIFIER, "Magnifier · M"),
];
const G_HISTORY: Group = &[(glyph::UNDO, "Undo · Ctrl+Z"), (glyph::REDO, "Redo · Ctrl+Y")];
const G_MORE: Group = &[(glyph::MORE, "More tools")];

/// The dock's groups for a stage `room` wide: every group in a wide stage, then the marking
/// tools go behind More, then the drawing tools.
fn groups(room: f32) -> Vec<Group> {
    let all = vec![G_SELECT, G_DRAW, G_MARK, G_MORE, G_HISTORY];
    if dock_width(&all) <= room {
        return all;
    }
    let less = vec![G_SELECT, G_DRAW, G_MORE, G_HISTORY];
    if dock_width(&less) <= room {
        return less;
    }
    vec![G_SELECT, G_MORE, G_HISTORY]
}

fn dock_width(groups: &[Group]) -> f32 {
    let cells: usize = groups.iter().map(|g| g.len()).sum();
    cells as f32 * CELL + (groups.len() - 1) as f32 * 9.0 + 8.0
}

pub struct Dock {
    pub rect: Rect,
    /// Each tool's rectangle with its tip.
    pub cells: Vec<(Rect, &'static str, &'static str)>,
    /// The options row's "…" cell and what it holds, when not every option fits.
    pub left: Option<(Rect, Left)>,
}

/// What the options row could not show: colours from this index on, and whole groups.
#[derive(Clone, Copy, Default)]
pub struct Left {
    pub colours: usize,
    pub widths: bool,
    pub ends: bool,
    pub arrange: bool,
}

/// The dock, centred at the stage's bottom. `tool` is the chosen one, `hover` a tip's text.
pub fn dock(p: &mut Painter, pal: &Palette, stage: Rect, tool: Tool, hover: Option<&str>, enabled: bool) -> Dock {
    dock_with(p, pal, stage, tool, hover, enabled, None)
}

/// What the options row shows: the tool's (or the selected object's) name, whether it has
/// arrow ends, and whether an object is selected (the arranging buttons).
#[derive(Clone, Copy)]
pub struct Opts<'a> {
    pub name: &'a str,
    pub ends: bool,
    pub object: bool,
    /// The "…" cell's flyout is open.
    pub more_open: bool,
}

/// The dock with the chosen tool's options as a row of the same panel, over the tools.
pub fn dock_with(p: &mut Painter, pal: &Palette, stage: Rect, tool: Tool, hover: Option<&str>, enabled: bool, opts: Option<Opts>) -> Dock {
    let groups = groups(stage.w - 2.0 * S4);
    let w = dock_width(&groups);
    let rect = Rect::new((stage.cx() - w / 2.0).round(), stage.bottom() - S4 - DOCK_H, w, DOCK_H);
    let mut left = None;
    match opts {
        Some(o) => {
            let whole = Rect::new(rect.x, rect.y - OPTIONS_H, rect.w, rect.h + OPTIONS_H);
            floating(p, pal, whole, R_DOCK);
            hline(p, pal.popup_line, rect.x + 1.0, rect.y, rect.w - 2.0);
            left = options(p, pal, Rect::new(rect.x, whole.y, rect.w, OPTIONS_H), o);
        }
        None => floating(p, pal, rect, R_DOCK),
    }
    let chosen = match tool {
        Tool::Select => icons::SELECT,
        Tool::Arrow => icons::ARROW,
        Tool::Redact => icons::REDACT,
        Tool::None => "",
    };
    let mut cells = Vec::new();
    let mut x = rect.x + 4.0;
    for (gi, g) in groups.iter().enumerate() {
        if gi > 0 {
            vline(p, pal.popup_line, x + 4.0, rect.y + 12.0, DOCK_H - 24.0);
            x += 9.0;
        }
        for (icon, tip) in g.iter() {
            let r = Rect::new(x, rect.y + 4.0, CELL, CELL);
            let redo = *icon == glyph::REDO;
            if !enabled || redo {
                p.icon(icon, 16.0, r.cx(), r.cy(), pal.faint);
            } else if *icon == chosen {
                p.rbox(r, 7.0, tint(pal, pal.popup));
                p.icon(icon, 16.0, r.cx(), r.cy(), pal.accent);
            } else {
                if hover == Some(*tip) {
                    p.rbox(r, 7.0, pal.hover);
                }
                p.icon(icon, 16.0, r.cx(), r.cy(), pal.text);
            }
            cells.push((r, *icon, *tip));
            x += CELL;
        }
    }
    Dock { rect, cells, left }
}

pub const SWATCHES: [Rgb; 6] = [RED, rgb(0xF2A31B), rgb(0x2E9E5B), rgb(0x2F7BF6), rgb(0x15171A), WHITE];

const OC: f32 = 30.0;

fn swatch(p: &mut Painter, pal: &Palette, sx: f32, cy: f32, c: Rgb, on: bool) {
    if on {
        p.ring(sx, cy, 11.0, 1.5, pal.accent, 1.0);
    }
    dot(p, sx, cy, 8.0, c);
    if (c == WHITE && !pal.dark) || (c == rgb(0x15171A) && pal.dark) {
        p.ring(sx, cy, 7.5, 1.0, pal.popup_line, 1.0);
    }
}

fn width_cells(p: &mut Painter, pal: &Palette, mut x: f32, cy: f32) {
    for (i, t) in [2.0_f32, 4.0, 6.0, 9.0].iter().enumerate() {
        let c = Rect::new(x, cy - 15.0, OC, 30.0);
        if i == 1 {
            p.rbox(c, 6.0, tint(pal, pal.popup));
        }
        let ink = if i == 1 { pal.accent } else { pal.text };
        p.rbox(Rect::new(c.x + 7.0, cy - t / 2.0, 16.0, *t), t / 2.0, ink);
        x += OC;
    }
}

fn end_cells(p: &mut Painter, pal: &Palette, mut x: f32, cy: f32) {
    for i in 0..3 {
        let c = Rect::new(x, cy - 15.0, OC, 30.0);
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
        x += OC;
    }
}

fn arrange_cells(p: &mut Painter, pal: &Palette, mut x: f32, cy: f32) {
    for icon in [icons::DUPLICATE, icons::BACKWARD, icons::FORWARD, glyph::DELETE] {
        p.icon(icon, 16.0, x + OC / 2.0, cy, pal.text);
        x += OC;
    }
}

/// The options row's layout, without a painter: which groups show in a row `w` wide whose name
/// is `name_w` wide. Groups leave in this order as the row narrows: the ends, the widths, the
/// arranging buttons, then colours from the right (the chosen one and one more always stay).
/// Anything that left is behind a "…" cell at the row's right end.
pub fn options_fit(w: f32, name_w: f32, ends: bool, object: bool) -> Left {
    let fixed = 14.0 + name_w + 10.0 + 6.0;
    let colours = 7.0 * 26.0;
    let widths = 9.0 + 4.0 * OC;
    let ends_w = if ends { 9.0 + 3.0 * OC } else { 0.0 };
    let arrange = if object { 4.0 * OC + 6.0 } else { 0.0 };
    if fixed + colours + widths + ends_w + arrange <= w {
        return Left { colours: 7, ..Default::default() };
    }
    let w = w - OC - 4.0;
    let mut left = Left { colours: 7, ends, ..Default::default() };
    if fixed + colours + widths + arrange <= w {
        return left;
    }
    left.widths = true;
    if fixed + colours + arrange <= w {
        return left;
    }
    left.arrange = object;
    left.colours = (((w - fixed) / 26.0).floor() as usize).clamp(2, 7);
    left
}

/// The options row: the name, the colours, the widths and the ends at the left; with an object
/// selected, Duplicate, Send backward, Bring forward and Delete at the right; "…" for the rest.
fn options(p: &mut Painter, pal: &Palette, r: Rect, o: Opts) -> Option<(Rect, Left)> {
    let cy = r.cy() + 1.0;
    let name_w = p.measure(Face::Ui, T_META, o.name);
    let left = options_fit(r.w, name_w, o.ends, o.object);
    let mut x = r.x + 14.0;
    p.text(Face::Ui, T_META, x, cy, o.name, pal.muted, name_w + 2.0);
    x += name_w + 10.0;
    for (i, c) in SWATCHES.iter().enumerate().take(left.colours) {
        swatch(p, pal, x + 13.0, cy, *c, i == 0);
        x += 26.0;
    }
    if left.colours == 7 {
        // More colours.
        p.icon(glyph::PLUS, 14.0, x + 13.0, cy, pal.muted);
        x += 26.0;
    }
    if !left.widths {
        vline(p, pal.popup_line, x + 4.0, cy - 9.0, 18.0);
        width_cells(p, pal, x + 9.0, cy);
        x += 9.0 + 4.0 * OC;
    }
    if o.ends && !left.ends {
        vline(p, pal.popup_line, x + 4.0, cy - 9.0, 18.0);
        end_cells(p, pal, x + 9.0, cy);
    }
    let mut right = r.right() - 4.0;
    let any = left.colours < 7 || left.widths || left.ends || left.arrange;
    let mut cell = None;
    if any {
        let c = Rect::new(right - OC, cy - 15.0, OC, 30.0);
        if o.more_open {
            p.rbox(c, 6.0, pal.press);
        }
        p.icon(glyph::MORE, 16.0, c.cx(), cy, pal.text);
        right = c.x;
        cell = Some((c, left));
    }
    if o.object && !left.arrange {
        if any {
            vline(p, pal.popup_line, right - 3.0, cy - 9.0, 18.0);
            right -= 6.0;
        }
        arrange_cells(p, pal, right - 4.0 * OC, cy);
    }
    cell
}

/// The flyout of the options row's "…": each group that did not fit as a labelled row.
pub fn options_flyout(p: &mut Painter, pal: &Palette, anchor: Rect, left: Left, bounds: Rect) {
    let mut rows: Vec<&str> = Vec::new();
    if left.colours < 7 {
        rows.push("Colour");
    }
    if left.widths {
        rows.push("Width");
    }
    if left.ends {
        rows.push("Ends");
    }
    if left.arrange {
        rows.push("Arrange");
    }
    const ROW: f32 = 38.0;
    let w = 72.0 + 4.0 * OC + 2.0 * S3;
    let h = rows.len() as f32 * ROW + 2.0 * S1;
    let x = (anchor.right() - w).clamp(bounds.x + S2, bounds.right() - w - S2);
    let r = Rect::new(x.round(), anchor.y - 8.0 - h, w, h);
    floating(p, pal, r, R_CARD);
    for (i, name) in rows.iter().enumerate() {
        let cy = r.y + S1 + i as f32 * ROW + ROW / 2.0;
        p.text(Face::Ui, T_META, r.x + S3 + 2.0, cy, name, pal.muted, 66.0);
        let cx_ = r.right() - S3 - 4.0 * OC;
        match *name {
            "Colour" => {
                let mut sx = cx_ + 13.0;
                for c in SWATCHES.iter().skip(left.colours) {
                    swatch(p, pal, sx, cy, *c, false);
                    sx += 26.0;
                }
                p.icon(glyph::PLUS, 14.0, sx, cy, pal.muted);
            }
            "Width" => width_cells(p, pal, cx_, cy),
            "Ends" => end_cells(p, pal, cx_, cy),
            _ => arrange_cells(p, pal, cx_, cy),
        }
    }
}

/// Zoom at the stage's bottom right: out, the percentage (a press fits), in.
pub fn zoom(p: &mut Painter, pal: &Palette, stage: Rect, percent: &str) {
    // No room beside the dock: the control goes (the keys and the More menu still zoom).
    if stage.w < dock_width(&groups(stage.w - 2.0 * S4)) + 2.0 * (ZOOM_W + S4 + S2) {
        return;
    }
    let cy = stage.bottom() - S4 - DOCK_H / 2.0;
    let right = stage.right() - S4;
    let ink = pal.muted;
    p.icon(glyph::ZOOM, 16.0, right - 14.0, cy, ink);
    p.text_center(Face::Ui, T_META, Rect::new(right - 28.0 - 44.0, cy - 10.0, 44.0, 20.0), percent, pal.text);
    p.icon(glyph::ZOOM_OUT, 16.0, right - 28.0 - 44.0 - 14.0, cy, ink);
}

// ---- The sample's annotations ------------------------------------------------------------------

/// A pixelated patch: a redaction.
pub fn pixelate(p: &mut Painter, r: Rect, seed: usize) {
    let cell = (r.h / 2.0).max(4.0);
    let cols = (r.w / cell).ceil() as usize;
    let old = p.clip(r);
    for j in 0..2 {
        for i in 0..cols {
            let t = ((i * 7 + j * 13 + seed * 5 + (i * i) % 5) % 9) as f32 / 8.0;
            let c = mix(rgb(0xE6E8EC), rgb(0x8C939D), 0.15 + 0.6 * t);
            p.fill(Rect::new(r.x + i as f32 * cell, r.y + j as f32 * cell, cell, cell), c);
        }
    }
    p.restore(old);
}

/// The handles of a selected object.
pub fn handle(p: &mut Painter, pal: &Palette, x: f32, y: f32) {
    dot(p, x, y, 5.5, WHITE);
    dot(p, x, y, 4.0, if pal.dark { ACCENT_LIGHT } else { pal.accent });
}

/// A numbered step, in the picture's own scale.
fn step(p: &mut Painter, cx_: f32, cy: f32, n: u32, s: f32) {
    let s = s.max(0.55);
    dot(p, cx_, cy, 13.0 * s, WHITE);
    dot(p, cx_, cy, 11.5 * s, RED);
    let r = Rect::new(cx_ - 13.0 * s, cy - 13.0 * s, 26.0 * s, 26.0 * s);
    p.text_center(Face::Semibold, 13.5 * s, r, &n.to_string(), WHITE);
}

/// The annotations of the web capture drawn in `pic`: a rectangle, an arrow with its label,
/// two steps and the redacted addresses. `selected` shows the arrow's handles.
pub fn annotations(p: &mut Painter, pal: &Palette, pic: Rect, selected: bool) {
    let s = pic.w / 812.0;
    let at = |fx: f32, fy: f32| (pic.x + pic.w * fx, pic.y + pic.h * fy);
    let (rx, ry, rw, rh) = web_at::REFUNDS;
    let r = Rect::new(pic.x + pic.w * rx, pic.y + pic.h * ry, pic.w * rw, pic.h * rh).inset(-4.0 * s);
    let path = Path::polygon(&[(r.x, r.y), (r.right(), r.y), (r.right(), r.bottom()), (r.x, r.bottom())]);
    p.stroke_path(&path, 3.0 * s, RED, 1.0);
    step(p, r.x, r.y, 1, s);
    // The arrow to Friday's bar, its label at the tail.
    let to = at(web_at::DIP.0, web_at::DIP.1 - 0.02);
    let from = (to.0 - 78.0 * s, to.1 - 62.0 * s);
    kit::arrow(p, from, to, 3.5 * s, RED);
    let label = "Friday: card reader down";
    let lw = p.measure(Face::Semibold, 13.0 * s, label) + 18.0 * s;
    let plate = Rect::new(from.0 - lw + 14.0 * s, from.1 - 24.0 * s, lw, 26.0 * s);
    p.rbox(plate, 5.0 * s, RED);
    p.text_center(Face::Semibold, 13.0 * s, plate, label, WHITE);
    step(p, plate.x, plate.y, 2, s);
    let (mx, my, mw, step, mh) = web_at::MAILS;
    for i in 0..5 {
        let y = pic.y + pic.h * (my + step * i as f32);
        if y + pic.h * mh > pic.bottom() - 14.0 * s {
            break;
        }
        pixelate(p, Rect::new(pic.x + pic.w * mx, y, pic.w * mw * 1.13, pic.h * mh), i);
    }
    if selected {
        handle(p, pal, from.0, from.1);
        handle(p, pal, to.0, to.1);
    }
}

// ---- The screen --------------------------------------------------------------------------------

pub struct Parts {
    pub card: Rect,
    pub stage: Rect,
    pub pic: Rect,
    pub bar: BarRects,
}

/// The window with the web capture open: the frame every editor still starts from.
pub fn base(p: &mut Painter, cx: &Cx, bar: &Bar, title: Title) -> Parts {
    let pal = cx.pal;
    shell::title(p, cx, title);
    let left = if cx.w >= STRIP_FROM { STRIP_W } else { 0.0 };
    if left > 0.0 {
        shell::strip(p, cx, WEB, None);
    }
    let card = shell::card(p, cx, left);
    let rects = command_bar(p, cx, card, bar);
    let stage = stage_rect(card);
    p.fill(stage, super::ds::stage(pal));
    let pic = fit(stage, ENTRIES[WEB].aspect(), 1624.0, dock_room(cx.h));
    lift(p, pal, pic);
    cx.shots.draw(p, WEB, pic, 0.0);
    Parts { card, stage, pic, bar: rects }
}

pub fn web_bar(cx: &Cx, state: &'static str) -> Bar<'static> {
    Bar {
        title: ENTRIES[WEB].title,
        meta: meta(WEB, cx.w),
        state,
        starred: false,
        text_on: false,
        deliver: Deliver::Ready,
        more_open: false,
        shot: WEB,
    }
}

pub fn zoom_text(pic: Rect) -> String {
    format!("{:.0}%", pic.w / 1624.0 * 100.0)
}

/// The editor: the Arrow tool chosen, the arrow just drawn selected, the pointer resting on
/// Redact.
pub fn editor(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let parts = base(p, cx, &web_bar(cx, "Saved"), Title::default());
    annotations(p, pal, parts.pic, true);
    let opts = (cx.h >= 600.0).then_some(Opts { name: "Arrow", ends: true, object: true, more_open: false });
    dock_with(p, pal, parts.stage, Tool::Arrow, None, true, opts);
    zoom(p, pal, parts.stage, &zoom_text(parts.pic));
}

/// A narrow window: the options that do not fit the row are behind its "…", shown open.
pub fn options_overflow(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let parts = base(p, cx, &web_bar(cx, "Saved"), Title::default());
    annotations(p, pal, parts.pic, true);
    let opts = Opts { name: "Arrow", ends: true, object: true, more_open: true };
    let d = dock_with(p, pal, parts.stage, Tool::Arrow, None, true, Some(opts));
    zoom(p, pal, parts.stage, &zoom_text(parts.pic));
    if let Some((cell, left)) = d.left {
        options_flyout(p, pal, cell, left, parts.stage);
    }
}
