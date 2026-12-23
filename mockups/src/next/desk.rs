//! The desktop the overlay screens sit on, and the parts everything outside the main window is
//! made of (`docs/ui-design-overlay.md`, "Foundations"): the frame, the handles, the plate and
//! the panel.
//!
//! Two kinds of thing are drawn over a desktop. **Marks** (frames, handles, crosshair, plates)
//! lie on pixels nobody chose, so they have one look in both themes: a light line with a dark
//! halo, and dark plates with white text. **Panels** (the dock, the bars, cards, menus) are the
//! toolkit's floating surface in the user's theme.

use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, Shade, mix, rgb};
use mdshared_ui::glyph;
use mdshared_ui::theme::Palette;

use super::content::ENTRIES;
use super::ds::*;

/// The made-up display: 1440 by 810 at 100 %, the taskbar 44 high.
pub const W: f32 = 1440.0;
pub const H: f32 = 810.0;
pub const TASKBAR: f32 = 44.0;
pub const FULL: Rect = Rect::new(0.0, 0.0, W, H);
/// The work area: the display without the taskbar.
pub const WORK: Rect = Rect::new(0.0, 0.0, W, H - TASKBAR);

// ---- Marks: one look over any desktop ----------------------------------------------------------

/// The ground of a plate: near black, 88 % opaque.
pub const PLATE: Rgb = rgb(0x111214);
pub const PLATE_A: f32 = 0.88;
/// The frame of a screenshot selection: the accent's light step, in both themes (the ground
/// under it is always the dimmed desktop).
pub const FRAME: Rgb = ACCENT_DARK;
/// The dimming of the frozen desktop.
pub const DIM: f32 = 0.45;

/// The frozen desktop dimmed, with the selection left bright.
pub fn dim(p: &mut Painter, hole: Option<Rect>) {
    match hole {
        None => p.fill_a(FULL, BLACK, DIM),
        Some(h) => {
            p.fill_a(Rect::new(0.0, 0.0, W, h.y), BLACK, DIM);
            p.fill_a(Rect::new(0.0, h.bottom(), W, H - h.bottom()), BLACK, DIM);
            p.fill_a(Rect::new(0.0, h.y, h.x, h.h), BLACK, DIM);
            p.fill_a(Rect::new(h.right(), h.y, W - h.right(), h.h), BLACK, DIM);
        }
    }
}

/// A line `t` thick just outside `r`.
pub fn border(p: &mut Painter, r: Rect, t: f32, c: Rgb, a: f32) {
    p.fill_a(Rect::new(r.x - t, r.y - t, r.w + 2.0 * t, t), c, a);
    p.fill_a(Rect::new(r.x - t, r.bottom(), r.w + 2.0 * t, t), c, a);
    p.fill_a(Rect::new(r.x - t, r.y, t, r.h), c, a);
    p.fill_a(Rect::new(r.right(), r.y, t, r.h), c, a);
}

/// The frame: a line of `c`, `t` thick, just outside `r`, and a dark hairline outside that, so
/// that the line shows on white and on black alike. Nothing is drawn inside `r`.
pub fn frame(p: &mut Painter, r: Rect, t: f32, c: Rgb) {
    border(p, r.inset(-t), 1.0, BLACK, 0.38);
    border(p, r, t, c, 1.0);
}

/// A dashed frame (a paused recording, a pin the mouse passes through).
pub fn frame_dashed(p: &mut Painter, r: Rect, t: f32, c: Rgb) {
    border(p, r.inset(-t), 1.0, BLACK, 0.30);
    border(p, r, t, BLACK, 0.45);
    let o = r.inset(-t / 2.0);
    let path = Path::polygon(&[(o.x, o.y), (o.right(), o.y), (o.right(), o.bottom()), (o.x, o.bottom())]);
    p.stroke_path_dashed(&path, t, 6.0, 5.0, c, 1.0);
}

/// One handle: a white dot with a dark rim and the frame's colour inside.
pub fn handle(p: &mut Painter, x: f32, y: f32, radius: f32, c: Rgb) {
    dot(p, x, y, radius + 1.0, mix(BLACK, c, 0.25));
    dot(p, x, y, radius, WHITE);
    dot(p, x, y, radius - 1.75, c);
}

/// The eight handles of a selection: corners 5, edge middles 4. Middles are left out on a side
/// shorter than 56, and all but the corners on a selection smaller than 24.
pub fn handles(p: &mut Painter, r: Rect, c: Rgb) {
    let (l, t, rr, b) = (r.x - 0.5, r.y - 0.5, r.right() + 0.5, r.bottom() + 0.5);
    if r.w >= 56.0 {
        handle(p, r.cx(), t, 4.0, c);
        handle(p, r.cx(), b, 4.0, c);
    }
    if r.h >= 56.0 {
        handle(p, l, r.cy(), 4.0, c);
        handle(p, rr, r.cy(), 4.0, c);
    }
    for (x, y) in [(l, t), (rr, t), (l, b), (rr, b)] {
        handle(p, x, y, 5.0, c);
    }
}

/// What a plate shows: words, lighter words, a swatch, an icon, a gap.
pub enum Bit<'a> {
    T(&'a str),
    Soft(&'a str),
    Mono(&'a str),
    Swatch(Rgb),
    Dot(Rgb),
    Icon(&'a str, Rgb),
    Sep,
}

pub const TAG_H: f32 = 24.0;

fn bits_width(p: &mut Painter, bits: &[Bit]) -> f32 {
    let mut w = 0.0;
    for b in bits {
        w += match b {
            Bit::T(s) => p.measure(Face::Semibold, T_META, s),
            Bit::Soft(s) => p.measure(Face::Ui, T_META, s),
            Bit::Mono(s) => p.measure(Face::Mono, T_META, s),
            Bit::Swatch(_) => 14.0,
            Bit::Dot(_) => 8.0,
            Bit::Icon(..) => 14.0,
            Bit::Sep => 1.0,
        } + 7.0;
    }
    w - 7.0
}

/// A plate: a dark box with white text, for a measure or a state lying on the desktop. Its left
/// top corner at `(x, y)`; returns its rectangle.
pub fn tag(p: &mut Painter, x: f32, y: f32, bits: &[Bit]) -> Rect {
    tag_h(p, x, y, TAG_H, 5.0, bits)
}

pub fn tag_h(p: &mut Painter, x: f32, y: f32, h: f32, radius: f32, bits: &[Bit]) -> Rect {
    let pad = if radius > 8.0 { 14.0 } else { 9.0 };
    let w = bits_width(p, bits) + 2.0 * pad;
    let r = Rect::new(x.round(), y.round(), w.ceil(), h);
    tag_ground(p, r, radius);
    let cy = r.cy();
    let mut x = r.x + pad;
    for b in bits {
        x += match b {
            Bit::T(s) => p.text(Face::Semibold, T_META, x, cy, s, WHITE, 600.0),
            Bit::Soft(s) => p.text(Face::Ui, T_META, x, cy, s, rgb(0xB9BEC6), 600.0),
            Bit::Mono(s) => p.text(Face::Mono, T_META, x, cy, s, WHITE, 600.0),
            Bit::Swatch(c) => {
                p.rbox(Rect::new(x, cy - 7.0, 14.0, 14.0), 3.0, WHITE);
                p.rbox(Rect::new(x + 1.0, cy - 6.0, 12.0, 12.0), 2.0, *c);
                14.0
            }
            Bit::Dot(c) => {
                dot(p, x + 4.0, cy, 4.0, *c);
                8.0
            }
            Bit::Icon(i, c) => {
                p.icon(i, 14.0, x + 7.0, cy, *c);
                14.0
            }
            Bit::Sep => {
                p.fill_a(Rect::new(x, cy - 6.0, 1.0, 12.0), WHITE, 0.22);
                1.0
            }
        } + 7.0;
    }
    r
}

/// The plate's ground: the dark fill and a faint light edge, which is what separates it from a
/// dark desktop.
pub fn tag_ground(p: &mut Painter, r: Rect, radius: f32) {
    p.rbox_a(r.inset(-1.0), radius + 1.0, WHITE, 0.16);
    p.rbox(r, radius, mix(PLATE, rgb(0x202226), 0.0));
    let _ = PLATE_A;
}

pub fn tag_width(p: &mut Painter, bits: &[Bit]) -> f32 {
    bits_width(p, bits) + 18.0
}

/// A plate that names a rectangle: over its top left corner, or inside it when there is no room
/// above.
pub fn tag_over(p: &mut Painter, r: Rect, bits: &[Bit]) -> Rect {
    let y = if r.y - TAG_H - 7.0 >= 4.0 { r.y - TAG_H - 7.0 } else { r.y + 8.0 };
    let x = if r.y - TAG_H - 7.0 >= 4.0 { r.x - 1.0 } else { r.x + 8.0 };
    tag(p, x, y, bits)
}

// ---- Pointers ----------------------------------------------------------------------------------

/// The arrow, its tip at `(x, y)`.
pub fn arrow_pointer(p: &mut Painter, x: f32, y: f32) {
    let shape = [(0.0, 0.0), (0.0, 16.5), (4.4, 12.8), (7.4, 19.4), (10.0, 18.2), (7.0, 11.8), (12.2, 11.8)];
    let at: Vec<(f32, f32)> = shape.iter().map(|&(dx, dy)| (x + dx, y + dy)).collect();
    p.polygon(&at, WHITE);
    p.stroke_path(&Path::polygon(&at), 1.0, BLACK, 1.0);
}

/// The text pointer.
pub fn ibeam(p: &mut Painter, x: f32, y: f32) {
    for (w, c) in [(3.0, WHITE), (1.0, BLACK)] {
        p.fill(Rect::new(x - w / 2.0, y - 9.0, w, 18.0), c);
        p.fill(Rect::new(x - 3.5, y - 9.0 - (w - 1.0) / 2.0, 7.0, w), c);
        p.fill(Rect::new(x - 3.5, y + 8.0 - (w - 1.0) / 2.0, 7.0, w), c);
    }
}

/// The crosshair across the display through `(x, y)`: a light and a dark hairline side by side,
/// with a gap round the point so the pixel aimed at is not covered.
pub fn crosshair(p: &mut Painter, x: f32, y: f32) {
    let gap = 7.0;
    for (o, c, a) in [(0.0, WHITE, 0.72), (1.0, BLACK, 0.42)] {
        p.fill_a(Rect::new(0.0, y + o, x - gap, 1.0), c, a);
        p.fill_a(Rect::new(x + gap + 1.0, y + o, W - x - gap, 1.0), c, a);
        p.fill_a(Rect::new(x + o, 0.0, 1.0, y - gap), c, a);
        p.fill_a(Rect::new(x + o, y + gap + 1.0, 1.0, H - y - gap), c, a);
    }
}

// ---- The desktop -------------------------------------------------------------------------------

fn wallpaper(p: &mut Painter, dark: bool) {
    // Three flat sweeps of one hue: a wallpaper, not a decoration of ours.
    let (base, a, b, c) = if dark {
        (rgb(0x141B29), rgb(0x1B2740), rgb(0x24335A), rgb(0x10151F))
    } else {
        (rgb(0xC7D5E6), rgb(0xB3C6DE), rgb(0xDCE6F1), rgb(0x9DB6D6))
    };
    p.fill(FULL, base);
    let sweep = |p: &mut Painter, y0: f32, y1: f32, bend: f32, col: Rgb| {
        let path = Path::new()
            .move_to(0.0, y0)
            .curve_to((W * 0.3, y0 - bend), (W * 0.6, y1 + bend), W, y1)
            .line_to(W, H)
            .line_to(0.0, H)
            .close();
        p.fill_path(&path, col, 1.0);
    };
    sweep(p, H * 0.30, H * 0.52, 190.0, a);
    sweep(p, H * 0.62, H * 0.40, -150.0, b);
    sweep(p, H * 0.80, H * 0.86, 120.0, c);
}

/// A program's window: a title row 32 high and a sample capture as its content. `r` is the
/// content's rectangle; returns the whole window's.
pub fn window(p: &mut Painter, cx: &Cx, dark: bool, r: Rect, entry: usize, tint: Rgb, active: bool) -> Rect {
    let outer = Rect::new(r.x, r.y - 32.0, r.w, r.h + 32.0);
    let k = if active { 1.0 } else { 0.55 };
    p.soft_shadow(outer, 8.0, &[Shade::new(0.0, 14.0, 36.0, 0.40), Shade::new(0.0, 2.0, 5.0, 0.28)], k * if dark { 1.0 } else { 0.7 });
    let bar = if dark { rgb(0x202124) } else { rgb(0xF1F2F4) };
    let ink = if dark { rgb(0xE4E6EA) } else { rgb(0x1F2328) };
    let soft = if dark { rgb(0x8B9099) } else { rgb(0x6A717B) };
    p.rbox(outer.inset(-1.0), 9.0, if dark { rgb(0x3A3C42) } else { rgb(0xB8BEC8) });
    p.rbox(outer, 8.0, bar);
    p.rbox(Rect::new(outer.x + 12.0, outer.y + 9.0, 14.0, 14.0), 4.0, tint);
    let e = &ENTRIES[entry];
    let title = format!("{} – {}", e.title, e.app);
    p.text(Face::Ui, T_META, outer.x + 34.0, outer.y + 16.0, &title, if active { ink } else { soft }, r.w - 150.0);
    for (i, g) in [glyph::WIN_MIN, glyph::WIN_MAX, glyph::WIN_CLOSE].into_iter().enumerate() {
        p.icon(g, 10.0, outer.right() - 115.0 + i as f32 * 46.0, outer.y + 16.0, soft);
    }
    let old = p.clip(r);
    cx.shots.draw(p, entry, r, 0.0);
    p.restore(old);
    outer
}

fn taskbar(p: &mut Painter, dark: bool, recording: Option<&str>) -> Rect {
    let bar = Rect::new(0.0, H - TASKBAR, W, TASKBAR);
    let (ground, ink) = if dark { (rgb(0x1C2028), rgb(0xE8EAEE)) } else { (rgb(0xE6ECF4), rgb(0x1F2328)) };
    p.fill(bar, ground);
    p.fill_a(Rect::new(0.0, bar.y, W, 1.0), ink, 0.10);
    let tiles = [rgb(0x2F6FEB), rgb(0x5B5BD6), rgb(0xC8553D), rgb(0x2E9E5B), rgb(0x6A717B), rgb(0xB0552F)];
    let x0 = W / 2.0 - tiles.len() as f32 * 20.0;
    for (i, c) in tiles.into_iter().enumerate() {
        let r = Rect::new(x0 + i as f32 * 40.0 + 8.0, bar.y + 10.0, 24.0, 24.0);
        p.rbox(r, 6.0, c);
        if i < 3 {
            p.rbox(Rect::new(r.cx() - 4.0, bar.bottom() - 4.0, 8.0, 2.5), 1.25, mix(ground, ink, 0.45));
        }
    }
    p.text_right(Face::Ui, T_MICRO, W - 14.0, bar.y + 15.0, "14:02", ink);
    p.text_right(Face::Ui, T_MICRO, W - 14.0, bar.y + 30.0, "23.12.2026", ink);
    p.icon(glyph::SPEAKER, 15.0, W - 98.0, bar.cy(), ink);
    p.icon(glyph::UP, 12.0, W - if recording.is_some() { 196.0 } else { 172.0 }, bar.cy(), ink);
    // mdcap's own icon in the tray: the logo's aperture in one ink, or red with the time.
    let tray = Rect::new(W - 150.0, bar.y + 10.0, 24.0, 24.0);
    match recording {
        Some(time) => {
            let w = p.measure(Face::Semibold, T_MICRO, time) + 22.0;
            let r = Rect::new(tray.right() - w, tray.y + 2.0, w, 20.0);
            p.rbox(r, 4.0, RED);
            dot(p, r.x + 9.0, r.cy(), 3.0, WHITE);
            p.text(Face::Semibold, T_MICRO, r.x + 16.0, r.cy(), time, WHITE, 60.0);
        }
        None => tray_mark(p, tray.cx(), tray.cy(), ink),
    }
    tray
}

/// The tray icon's shape: a ring with the aperture's six blades hinted, in one ink.
pub fn tray_mark(p: &mut Painter, cx: f32, cy: f32, ink: Rgb) {
    p.ring(cx, cy, 6.5, 1.4, ink, 1.0);
    dot(p, cx, cy, 2.2, ink);
}

/// Which windows the desktop has open.
#[derive(Clone, Copy, PartialEq)]
pub enum Front {
    /// The web dashboard in front of the code editor and the terminal.
    Web,
    /// The invoice in front (text recognition).
    Invoice,
    /// A long article in a reader's window (scrolling capture).
    Article,
    /// The video player, wide (recording).
    Video,
}

pub struct Desk {
    /// The front window's content, and the whole window.
    pub content: Rect,
    pub window: Rect,
    /// The code editor's content behind it.
    pub code: Rect,
    pub tray: Rect,
}

/// The whole desktop. `recording` shows the tray icon red with a time.
pub fn desk(p: &mut Painter, cx: &Cx, dark: bool, front: Front, recording: Option<&str>) -> Desk {
    wallpaper(p, dark);
    let code = Rect::new(44.0, 78.0, 640.0, 404.0);
    window(p, cx, dark, code, 1, rgb(0x5B5BD6), false);
    let term = Rect::new(84.0, 506.0, 416.0, 220.0);
    if front != Front::Video {
        window(p, cx, dark, Rect::new(term.x, term.y, term.w, 260.0), 4, rgb(0x6A717B), false);
    }
    let (content, entry, tint) = match front {
        Front::Web => (Rect::new(548.0, 150.0, 812.0, 460.0), 0, rgb(0x2F6FEB)),
        Front::Invoice => (Rect::new(700.0, 96.0, 440.0, 576.0), 3, rgb(0x2F6FEB)),
        Front::Article => (Rect::new(760.0, 96.0, 400.0, 600.0), 7, rgb(0x2F6FEB)),
        Front::Video => (Rect::new(420.0, 170.0, 800.0, 450.0), 2, rgb(0xC8553D)),
    };
    if front == Front::Invoice {
        window(p, cx, dark, Rect::new(210.0, 250.0, 640.0, 362.0), 0, rgb(0x2F6FEB), false);
    }
    let outer = match front {
        Front::Article => {
            // The reader shows the article scrolled: the window is a view on a longer page.
            let outer = window(p, cx, dark, content, 7, rgb(0x2F6FEB), true);
            article(p, cx, content, 0.0);
            outer
        }
        _ => window(p, cx, dark, content, entry, tint, true),
    };
    let tray = taskbar(p, dark, recording);
    Desk { content, window: outer, code, tray }
}

/// The long article drawn into `view`, scrolled down by `by` of its own pixels.
pub fn article(p: &mut Painter, cx: &Cx, view: Rect, by: f32) {
    let old = p.clip(view);
    cx.shots.draw(p, 7, Rect::new(view.x, view.y - by, 400.0, 1480.0), 0.0);
    // The page's scroll bar.
    let track = view.h - 8.0;
    let thumb = track * view.h / 1480.0;
    p.rbox_a(Rect::new(view.right() - 7.0, view.y + 4.0 + (track - thumb) * by / (1480.0 - view.h), 4.0, thumb), 2.0, BLACK, 0.32);
    p.restore(old);
}

// ---- Panels ------------------------------------------------------------------------------------

/// A panel lying on the desktop: the toolkit's floating surface, with a shadow deep enough to
/// part it from a busy picture.
pub fn panel(p: &mut Painter, pal: &Palette, r: Rect, radius: f32) {
    let k = if pal.dark { 1.0 } else { 0.6 };
    p.soft_shadow(r, radius, &[Shade::new(0.0, 8.0, 24.0, 0.42), Shade::new(0.0, 1.0, 3.0, 0.34)], k);
    // On a dark desktop a dark panel needs its edge; on a light one, a light panel does.
    p.rbox(r.inset(-1.0), radius + 1.0, if pal.dark { rgb(0x4A4D55) } else { rgb(0xB9BFC9) });
    p.rbox(r, radius, pal.popup);
}

pub fn divider(p: &mut Painter, pal: &Palette, x: f32, cy: f32) {
    p.fill(Rect::new(x, cy - 10.0, 1.0, 20.0), pal.popup_line);
}

/// A cell of a panel: an icon, chosen (accent tint) or hovered or plain. Cells are 36 square.
#[derive(Clone, Copy, PartialEq)]
pub enum Cell {
    Rest,
    Hover,
    On,
    /// On, in recording red.
    Red,
    Off,
}

pub fn cell(p: &mut Painter, pal: &Palette, r: Rect, icon: &str, st: Cell) {
    match st {
        Cell::On => {
            p.rbox(r, 7.0, tint(pal, pal.popup));
            p.icon(icon, 16.0, r.cx(), r.cy(), pal.accent);
        }
        Cell::Red => {
            p.rbox(r, 7.0, mix(pal.popup, RED, if pal.dark { 0.26 } else { 0.14 }));
            p.icon(icon, 16.0, r.cx(), r.cy(), if pal.dark { rgb(0xFF8589) } else { rgb(0xCE2C31) });
        }
        Cell::Hover => {
            p.rbox(r, 7.0, pal.hover);
            p.icon(icon, 16.0, r.cx(), r.cy(), pal.text);
        }
        Cell::Rest => p.icon(icon, 16.0, r.cx(), r.cy(), pal.text),
        Cell::Off => p.icon(icon, 16.0, r.cx(), r.cy(), pal.faint),
    }
}

/// A cell with a value and a chevron ("60 fps v"): returns its width. `icon` leads when given.
pub fn value_cell(p: &mut Painter, pal: &Palette, x: f32, cy: f32, icon: Option<&str>, label: &str, chevron: bool, st: Cell) -> f32 {
    let lw = p.measure(Face::Ui, T_BODY, label);
    let w = 10.0 + if icon.is_some() { 22.0 } else { 0.0 } + lw + if chevron { 20.0 } else { 0.0 } + 10.0;
    let r = Rect::new(x, cy - 16.0, w, 32.0);
    let ink = match st {
        Cell::On => {
            p.rbox(r, 6.0, tint(pal, pal.popup));
            pal.accent
        }
        Cell::Hover => {
            p.rbox(r, 6.0, pal.hover);
            pal.text
        }
        Cell::Off => pal.faint,
        _ => pal.text,
    };
    let mut tx = r.x + 10.0;
    if let Some(i) = icon {
        p.icon(i, 16.0, tx + 8.0, cy, ink);
        tx += 22.0;
    }
    p.text(Face::Ui, T_BODY, tx, cy, label, ink, lw + 2.0);
    if chevron {
        p.icon(glyph::DOWN, 12.0, r.right() - 14.0, cy, if st == Cell::On { pal.accent } else { pal.muted });
    }
    w
}
