//! Pieces every screen shares: icons the toolkit's `glyph` set lacks, small buttons the toolkit has
//! no widget for, the made-up desktop behind the overlay screens, and the sample capture with its
//! annotations.
//!
//! Everything here is drawn from `Painter` primitives; nothing takes input.

use mdshared_ui::chrome::{WIN_BTN_W, WinButton, draw_win_button};
use mdshared_ui::gfx::{Along, Face, Painter, Path, Rect, Rgb, mix, rgb};
use mdshared_ui::glyph;
use mdshared_ui::theme::Palette;

pub const WHITE: Rgb = [255, 255, 255];
pub const BLACK: Rgb = [0, 0, 0];
/// The colour of recording and of the sample annotations.
pub const RED: Rgb = rgb(0xE5484D);
pub const AMBER: Rgb = rgb(0xF5A524);

// Icons the toolkit's set does not have, on the same 16 px grid, drawn as strokes.
pub const I_ARROW: &str = "M3 13L13 3M7 3h6v6";
pub const I_LINE: &str = "M3 13L13 3";
pub const I_RECT: &str = "M2.5 3.5h11v9h-11z";
pub const I_ELLIPSE: &str = "M2 8a6 4.5 0 1 0 12 0a6 4.5 0 1 0-12 0z";
pub const I_MARKER: &str = "M9.5 2.5l4 4-6 6h-4v-4zM2.5 14.5h11";
pub const I_TEXT: &str = "M3.5 4.5V3h9v1.5M8 3v10M6 13h4";
pub const I_STEP: &str = "M2 8a6 6 0 1 0 12 0a6 6 0 1 0-12 0zM7 6.2l1.3-1v5.8";
pub const I_CALLOUT: &str = "M2.5 3h11a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5H7l-3 2.5V11H2.5a.5 .5 0 0 1-.5-.5v-7a.5 .5 0 0 1 .5-.5z";
pub const I_REDACT: &str = "M3 3h3v3H3zM10 3h3v3h-3zM6.5 6.5h3v3h-3zM3 10h3v3H3zM10 10h3v3h-3z";
pub const I_SPOT: &str = "M2 3h12v10H2zM5.5 8a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0z";
pub const I_RULER: &str = "M2 10.5l8.5-8.5 3.5 3.5-8.5 8.5zM5 8.5l1.5 1.5M7 6.5l1.5 1.5M9 4.5l1.5 1.5";
pub const I_EYEDROP: &str = "M10.5 2.5a1.6 1.6 0 0 1 3 3l-2 2 .7 .7-1 1-.7-.7-5 5H3.5v-2l5-5-.7-.7 1-1 .7 .7z";
pub const I_STAR: &str = "M8 2l1.8 3.8 4.2 .5-3.1 2.9 .8 4.1L8 11.3l-3.7 2 .8-4.1L2 6.3l4.2-.5z";
pub const I_CAMERA: &str = "M2.5 5h2.2l1-1.5h4.6l1 1.5h2.2a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5h-11a.5 .5 0 0 1-.5-.5v-7a.5 .5 0 0 1 .5-.5zM5.7 8.8a2.3 2.3 0 1 0 4.6 0a2.3 2.3 0 1 0-4.6 0z";
pub const I_VIDEO: &str = "M2.5 4.5h7a.5 .5 0 0 1 .5 .5v6a.5 .5 0 0 1-.5 .5h-7a.5 .5 0 0 1-.5-.5V5a.5 .5 0 0 1 .5-.5zM10 7l4-2v6l-4-2z";
pub const I_GRID: &str = "M2.5 2.5h4.5v4.5H2.5zM9 2.5h4.5v4.5H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z";
pub const I_OCR: &str = "M2 5V3h2M12 3h2v2M14 11v2h-2M4 13H2v-2M5 6h6M5 8.5h6M5 11h4";
pub const I_CROP: &str = "M4 1.5v10.5h10.5M1.5 4h10.5v10.5";
pub const I_SOUND: &str = "M2.5 6.5h2.5l3-2.5v8l-3-2.5H2.5zM10.5 5.5a3.5 3.5 0 0 1 0 5M12.3 3.8a6 6 0 0 1 0 8.4";

/// A floating card: the toolkit's popup colours with its shadow.
pub fn panel(p: &mut Painter, pal: &Palette, r: Rect, radius: f32) {
    p.shadow(r, radius, pal.dark);
    p.frame(r, radius, pal.popup, pal.popup_line);
}

/// A filled circle.
pub fn dot(p: &mut Painter, cx: f32, cy: f32, radius: f32, c: Rgb) {
    p.rbox(
        Rect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0),
        radius,
        c,
    );
}

/// A line one device pixel wide down a bar, between groups of buttons.
pub fn divider_v(p: &mut Painter, pal: &Palette, x: f32, y: f32, h: f32) {
    let px = p.px();
    p.fill(Rect::new(x, y, px, h), pal.line);
}

pub fn divider_h(p: &mut Painter, pal: &Palette, x: f32, y: f32, w: f32) {
    let px = p.px();
    p.fill(Rect::new(x, y, w, px), pal.line);
}

/// A rectangle's outline, `width` thick, inside `r`.
pub fn outline(p: &mut Painter, r: Rect, width: f32, c: Rgb) {
    p.fill(Rect::new(r.x, r.y, r.w, width), c);
    p.fill(Rect::new(r.x, r.bottom() - width, r.w, width), c);
    p.fill(Rect::new(r.x, r.y, width, r.h), c);
    p.fill(Rect::new(r.right() - width, r.y, width, r.h), c);
}

/// A square button that holds only an icon. `on` is the chosen tool.
pub fn icon_btn(p: &mut Painter, pal: &Palette, r: Rect, icon: &str, on: bool) {
    if on {
        p.rbox(r, 5.0, mix(pal.popup, pal.accent, 0.22));
    }
    let ink = if on { pal.accent } else { pal.text };
    p.icon(icon, 16.0, r.cx(), r.cy(), ink);
}

/// A button with no frame: an icon and a label. Returns its width.
pub fn label_btn(p: &mut Painter, pal: &Palette, x: f32, cy: f32, icon: &str, label: &str) -> f32 {
    p.icon(icon, 15.0, x + 14.0, cy, pal.text);
    let w = p.text(Face::Ui, 13.0, x + 28.0, cy, label, pal.text, 200.0);
    28.0 + w + 10.0
}

/// A key cap: "PrtSc", "Win", "Shift".
pub fn keycap(p: &mut Painter, pal: &Palette, x: f32, cy: f32, label: &str) -> f32 {
    let w = p.measure(Face::Ui, 12.0, label) + 16.0;
    let r = Rect::new(x, cy - 12.0, w, 24.0);
    p.frame(r, 5.0, pal.field, pal.popup_line);
    p.text_center(Face::Ui, 12.0, r, label, pal.text);
    w
}

/// A star filled with a colour, 16 px, its box's corner at `(x, y)`.
pub fn star(p: &mut Painter, x: f32, y: f32, c: Rgb) {
    let old = p.offset(x, y);
    p.fill_path(&Path::svg(I_STAR), c, 1.0);
    p.restore_offset(old);
}

// ----------------------------------------------------------------------------------------------
// The made-up desktop.

/// The size the overlay screens are drawn at.
pub const DESK_W: f32 = 1720.0;
pub const DESK_H: f32 = 900.0;
pub const TASKBAR_H: f32 = 48.0;

/// Where the made-up browser window is; the aim screen outlines it.
pub const BROWSER: Rect = Rect::new(640.0, 150.0, 900.0, 600.0);
/// The sample selection, inside the browser window.
pub const SEL: Rect = Rect::new(664.0, 236.0, 812.0, 460.0);

fn wallpaper(p: &mut Painter, pal: &Palette, w: f32, h: f32) {
    let (a, b) = if pal.dark {
        (rgb(0x16233F), rgb(0x47285A))
    } else {
        (rgb(0x86B6E6), rgb(0xE6B4C8))
    };
    p.gradient(Rect::new(0.0, 0.0, w, h), 0.0, a, b, Along::X, 1.0);
    p.rbox_a(
        Rect::new(w * 0.52, -h * 0.45, h * 1.3, h * 1.3),
        h * 0.65,
        WHITE,
        0.07,
    );
    p.rbox_a(
        Rect::new(-h * 0.3, h * 0.45, h, h),
        h * 0.5,
        WHITE,
        0.05,
    );
}

/// A window frame with a title row; returns the area under the title.
fn app_window(p: &mut Painter, pal: &Palette, r: Rect, title: &str) -> Rect {
    const TITLE: f32 = 34.0;
    p.shadow(r, 8.0, pal.dark);
    p.rbox(r, 8.0, pal.page);
    let old = p.clip(Rect::new(r.x, r.y, r.w, TITLE));
    p.rbox(r, 8.0, pal.title);
    p.restore(old);
    p.text(
        Face::Ui,
        12.5,
        r.x + 14.0,
        r.y + TITLE / 2.0,
        title,
        pal.text,
        r.w - 180.0,
    );
    let buttons = [WinButton::Min, WinButton::Max, WinButton::Close];
    for (i, b) in buttons.into_iter().enumerate() {
        let x = r.right() - WIN_BTN_W * (3 - i) as f32;
        draw_win_button(
            p,
            pal,
            b,
            Rect::new(x, r.y, WIN_BTN_W, TITLE),
            false,
            false,
            false,
        );
    }
    Rect::new(r.x, r.y + TITLE, r.w, r.h - TITLE)
}

const CODE: [&str; 18] = [
    "//! The window's chrome: title row and backdrop.",
    "",
    "pub fn draw_chrome(p: &mut Painter, pal: &Palette) {",
    "    let bar = Rect::new(0.0, 0.0, W, TITLE_H);",
    "    p.fill_a_over_chrome(bar, pal.title, 0.72);",
    "    for (i, b) in BUTTONS.into_iter().enumerate() {",
    "        let r = win_button_rect(W, i);",
    "        draw_win_button(p, pal, b, r, false, false, false);",
    "    }",
    "}",
    "",
    "/// Off when the window is not the active one.",
    "pub fn backdrop(active: bool, contrast: bool) -> Backdrop {",
    "    match (active, contrast) {",
    "        (_, true) => Backdrop::None,",
    "        (true, false) => Backdrop::Acrylic,",
    "        (false, false) => Backdrop::Solid,",
    "    }",
];

fn editor_window(p: &mut Painter, pal: &Palette, r: Rect) {
    let c = app_window(p, pal, r, "chrome.rs - mdshared-ui - mdedit");
    let side = Rect::new(c.x, c.y, 170.0, c.h);
    let old = p.clip(Rect::new(r.x, c.y, r.w, c.h));
    p.rbox(Rect::new(r.x, r.y, 170.0, r.h), 8.0, pal.bar);
    p.restore(old);
    let files = [
        "src", "  anim.rs", "  chrome.rs", "  frost.rs", "  gfx.rs", "  host.rs", "  menu.rs",
        "  theme.rs", "examples", "  host.rs", "  tray.rs",
    ];
    for (i, name) in files.iter().enumerate() {
        let y = side.y + 22.0 + i as f32 * 24.0;
        if i == 2 {
            p.rbox(Rect::new(side.x + 6.0, y - 11.0, side.w - 12.0, 22.0), 4.0, pal.on);
        }
        let ink = if name.starts_with(' ') { pal.text } else { pal.muted };
        p.text(Face::Ui, 12.5, side.x + 14.0, y, name, ink, side.w - 20.0);
    }
    for (i, line) in CODE.iter().enumerate() {
        let y = c.y + 24.0 + i as f32 * 21.0;
        let n = format!("{}", i + 1);
        p.text_right(Face::Mono, 12.0, side.right() + 34.0, y, &n, pal.faint);
        let ink = if line.trim_start().starts_with("//") {
            pal.muted
        } else {
            pal.text
        };
        p.text(Face::Mono, 12.5, side.right() + 48.0, y, line, ink, c.w - side.w - 60.0);
    }
}

const PULLS: [(&str, &str, bool); 7] = [
    ("frost: keep the backdrop while a popup is open", "#232 opened 2 hours ago by Kaan88", true),
    ("host: present the first frame before the window shows", "#229 opened yesterday by Kaan88", true),
    ("menu: Escape closes the submenu, not the menu", "#227 opened 2 days ago by Kaan88", false),
    ("textarea: caret height from the line box", "#224 opened 3 days ago by Kaan88", true),
    ("tray: sturdier re-entry on Windows", "#221 opened 4 days ago by Kaan88", false),
    ("docs: the catalogue's index of needs", "#219 opened 5 days ago by Kaan88", true),
    ("gfx: dashed frames fitted round the corner", "#214 opened last week by Kaan88", true),
];

fn browser_window(p: &mut Painter, pal: &Palette, r: Rect) {
    let c = app_window(p, pal, r, "Pull requests - Kaan88/markdown-shared-rs - Edge");
    // The address row.
    p.fill(Rect::new(c.x, c.y, c.w, 40.0), pal.bar);
    let field = Rect::new(c.x + 96.0, c.y + 6.0, c.w - 200.0, 28.0);
    p.frame(field, 14.0, pal.field, pal.line);
    p.icon(glyph::LOCK, 13.0, field.x + 16.0, field.cy(), pal.muted);
    p.text(
        Face::Ui,
        12.5,
        field.x + 30.0,
        field.cy(),
        "github.com/Kaan88/markdown-shared-rs/pulls",
        pal.text,
        field.w - 40.0,
    );
    p.icon(glyph::BACK, 15.0, c.x + 22.0, c.y + 20.0, pal.muted);
    p.icon(glyph::FORWARD, 15.0, c.x + 48.0, c.y + 20.0, pal.faint);
    p.icon(glyph::RELOAD, 15.0, c.x + 74.0, c.y + 20.0, pal.muted);

    let x = c.x + 36.0;
    let mut y = c.y + 78.0;
    p.text(Face::Semibold, 22.0, x, y, "Pull requests", pal.text, 400.0);
    let open = Rect::new(x, y + 26.0, 84.0, 26.0);
    p.rbox(open, 13.0, mix(pal.page, pal.accent, 0.16));
    p.text_center(Face::Semibold, 12.0, open, "5 open", pal.accent);
    p.text(Face::Ui, 12.5, x + 98.0, open.cy(), "226 closed", pal.muted, 200.0);
    let new = Rect::new(c.right() - 36.0 - 150.0, y - 14.0, 150.0, 32.0);
    p.rbox(new, 6.0, rgb(0x2DA44E));
    p.text_center(Face::Semibold, 13.0, new, "New pull request", WHITE);
    y += 70.0;

    let list = Rect::new(x, y, c.w - 72.0, PULLS.len() as f32 * 56.0);
    p.frame(list, 8.0, pal.field, pal.line);
    for (i, (title, meta, passed)) in PULLS.iter().enumerate() {
        let row = Rect::new(list.x, list.y + i as f32 * 56.0, list.w, 56.0);
        if i > 0 {
            divider_h(p, pal, row.x, row.y, row.w);
        }
        let mark = if *passed { rgb(0x2DA44E) } else { AMBER };
        p.icon(glyph::REPLACE, 15.0, row.x + 24.0, row.y + 20.0, rgb(0x2DA44E));
        p.text(Face::Semibold, 14.0, row.x + 44.0, row.y + 20.0, title, pal.text, row.w - 190.0);
        p.text(Face::Ui, 12.0, row.x + 44.0, row.y + 40.0, meta, pal.muted, row.w - 190.0);
        dot(p, row.right() - 110.0, row.y + 28.0, 4.5, mark);
        let state = if *passed { "Checks pass" } else { "Running" };
        p.text(Face::Ui, 12.0, row.right() - 98.0, row.y + 28.0, state, pal.muted, 90.0);
    }
}

fn taskbar(p: &mut Painter, pal: &Palette, w: f32, h: f32) {
    let bar = Rect::new(0.0, h - TASKBAR_H, w, TASKBAR_H);
    p.fill_a(bar, pal.title, 0.86);
    let px = p.px();
    p.fill_a(Rect::new(0.0, bar.y, w, px), pal.text, 0.12);
    let tiles = [rgb(0x0F6CBD), rgb(0x2DA44E), rgb(0xC239B3), rgb(0xCA5010), rgb(0x8764B8)];
    let x0 = w / 2.0 - tiles.len() as f32 * 22.0;
    for (i, c) in tiles.into_iter().enumerate() {
        let r = Rect::new(x0 + i as f32 * 44.0 + 8.0, bar.y + 10.0, 28.0, 28.0);
        p.rbox(r, 6.0, c);
    }
    tray_clock(p, pal, w, bar);
}

/// The right end of the taskbar: tray icons and the clock. Returns the rectangle of mdcap's icon.
pub fn tray_clock(p: &mut Painter, pal: &Palette, w: f32, bar: Rect) -> Rect {
    p.text_right(Face::Ui, 12.0, w - 16.0, bar.y + 17.0, "14:02", pal.text);
    p.text_right(Face::Ui, 12.0, w - 16.0, bar.y + 33.0, "04.12.2026", pal.text);
    p.icon(I_SOUND, 15.0, w - 104.0, bar.cy(), pal.text);
    let cam = Rect::new(w - 150.0, bar.y + 8.0, 32.0, 32.0);
    p.icon(I_CAMERA, 16.0, cam.cx(), cam.cy(), pal.text);
    p.icon(glyph::UP, 13.0, w - 172.0, bar.cy(), pal.text);
    cam
}

/// The windows of the made-up desktop, with no wallpaper under them.
pub fn desktop_windows(p: &mut Painter, pal: &Palette) {
    editor_window(p, pal, Rect::new(70.0, 60.0, 760.0, 540.0));
    browser_window(p, pal, BROWSER);
}

/// The whole made-up desktop at [`DESK_W`] by [`DESK_H`].
pub fn desktop(p: &mut Painter, pal: &Palette) {
    wallpaper(p, pal, DESK_W, DESK_H);
    desktop_windows(p, pal);
    taskbar(p, pal, DESK_W, DESK_H);
}

/// Only the wallpaper and a taskbar, at any size (the tray screen).
pub fn bare_desktop(p: &mut Painter, pal: &Palette, w: f32, h: f32) -> Rect {
    wallpaper(p, pal, w, h);
    let bar = Rect::new(0.0, h - TASKBAR_H, w, TASKBAR_H);
    p.fill_a(bar, pal.title, 0.86);
    let px = p.px();
    p.fill_a(Rect::new(0.0, bar.y, w, px), pal.text, 0.12);
    tray_clock(p, pal, w, bar)
}

// ----------------------------------------------------------------------------------------------
// The sample capture.

/// An arrow from one point to another with a filled head.
pub fn arrow(p: &mut Painter, from: (f32, f32), to: (f32, f32), width: f32, c: Rgb) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let (ux, uy) = (dx / len, dy / len);
    let head = width * 4.2;
    let base = (to.0 - ux * head, to.1 - uy * head);
    let shaft = Path::new().move_to(from.0, from.1).line_to(base.0, base.1);
    p.stroke_path(&shaft, width, c, 1.0);
    let half = head * 0.55;
    p.polygon(
        &[
            to,
            (base.0 - uy * half, base.1 + ux * half),
            (base.0 + uy * half, base.1 - ux * half),
        ],
        c,
    );
}

/// A numbered step marker.
pub fn step(p: &mut Painter, cx: f32, cy: f32, n: u32, c: Rgb) {
    dot(p, cx, cy, 14.0, WHITE);
    dot(p, cx, cy, 12.5, c);
    let r = Rect::new(cx - 13.0, cy - 13.0, 26.0, 26.0);
    p.text_center(Face::Semibold, 14.0, r, &n.to_string(), WHITE);
}

/// The rectangle annotation of the sample capture, relative to the capture's corner: the editor
/// shows it as the selected object.
pub const NOTE_RECT: Rect = Rect::new(6.0, 93.0, 650.0, 62.0);

/// The annotations of the sample capture, in desktop coordinates (inside [`SEL`]).
pub fn annotations(p: &mut Painter, pal: &Palette) {
    // A rectangle round the first pull request.
    let first = Rect::new(SEL.x + NOTE_RECT.x, SEL.y + NOTE_RECT.y, NOTE_RECT.w, NOTE_RECT.h);
    let path = Path::polygon(&[
        (first.x, first.y),
        (first.right(), first.y),
        (first.right(), first.bottom()),
        (first.x, first.bottom()),
    ]);
    p.stroke_path(&path, 3.0, RED, 1.0);
    // An arrow to the third row's state, and a label at the arrow's tail.
    arrow(p, (SEL.x + 610.0, SEL.y + 318.0), (SEL.x + 718.0, SEL.y + 248.0), 4.0, RED);
    let label = "backdrop gone after this";
    let w = p.measure(Face::Semibold, 15.0, label) + 20.0;
    let plate = Rect::new(SEL.x + 640.0 - w, SEL.y + 320.0, w, 30.0);
    p.rbox(plate, 5.0, RED);
    p.text_center(Face::Semibold, 15.0, plate, label, WHITE);
    // Two steps.
    step(p, SEL.x + 16.0, SEL.y + NOTE_RECT.y, 1, RED);
    step(p, SEL.x + 16.0, SEL.y + 236.0, 2, RED);
    // A pixelated redaction over the author in two rows, measured from the row's own text.
    let lead = p.measure(Face::Ui, 12.0, "#224 opened 3 days ago ");
    let name = p.measure(Face::Ui, 12.0, "by Kaan88");
    for row in 0..2 {
        let cy = SEL.y + 96.0 + (3 + row) as f32 * 56.0 + 40.0;
        let r = Rect::new(SEL.x + 56.0 + lead - 3.0, cy - 9.0, name + 6.0, 18.0);
        let cell = 6.0;
        let (cols, rows) = ((r.w / cell).ceil() as usize, (r.h / cell) as usize);
        for j in 0..rows {
            for i in 0..cols {
                let t = ((i * 7 + j * 13 + row * 5) % 9) as f32 / 8.0;
                let c = mix(pal.field, pal.muted, 0.25 + 0.5 * t);
                let x = r.x + i as f32 * cell;
                let cw = cell.min(r.right() - x);
                p.fill(Rect::new(x, r.y + j as f32 * cell, cw, cell), c);
            }
        }
    }
}
/// A piece of the made-up desktop, with the sample annotations, `w` by `h` from [`SEL`]'s corner,
/// drawn with its corner at `(x, y)`.
pub fn capture_piece(p: &mut Painter, pal: &Palette, x: f32, y: f32, w: f32, h: f32, annotated: bool) {
    let old_clip = p.clip(Rect::new(x, y, w, h));
    let old = p.offset(x - SEL.x, y - SEL.y);
    p.fill(SEL, pal.page);
    desktop_windows(p, pal);
    if annotated {
        annotations(p, pal);
    }
    p.restore_offset(old);
    p.restore(old_clip);
}

/// A made-up thumbnail: a wallpaper and a few boxes, different for each `seed`.
pub fn thumb(p: &mut Painter, pal: &Palette, r: Rect, seed: usize) {
    let old = p.clip(r);
    let tints = [rgb(0x0F6CBD), rgb(0x8764B8), rgb(0x2DA44E), rgb(0xCA5010), rgb(0xC239B3)];
    let tint = tints[seed % tints.len()];
    let (a, b) = if pal.dark {
        (mix(rgb(0x16233F), tint, 0.18), rgb(0x2A2238))
    } else {
        (mix(rgb(0x9CC3EA), tint, 0.2), rgb(0xEACBD8))
    };
    p.gradient(r, 4.0, a, b, Along::X, 1.0);
    let s = r.w / 200.0;
    let wx = r.x + (10.0 + (seed * 17 % 30) as f32) * s;
    let wy = r.y + (10.0 + (seed * 11 % 14) as f32) * s;
    let win = Rect::new(wx, wy, r.w * (0.52 + (seed % 3) as f32 * 0.1), r.h * 0.7);
    p.rbox(win, 3.0, pal.page);
    p.fill(Rect::new(win.x, win.y, win.w, 7.0 * s), pal.title);
    for i in 0..5 {
        let lw = win.w * (0.35 + ((seed + i * 3) % 5) as f32 * 0.11);
        p.rbox(
            Rect::new(win.x + 8.0 * s, win.y + (16.0 + i as f32 * 13.0) * s, lw, 4.0 * s),
            2.0 * s,
            if i == 0 { tint } else { pal.faint },
        );
    }
    if seed % 2 == 1 {
        let side = Rect::new(r.right() - r.w * 0.38, r.y + r.h * 0.3, r.w * 0.32, r.h * 0.55);
        p.rbox(side, 3.0, pal.field);
        p.rbox(Rect::new(side.x + 6.0 * s, side.y + 8.0 * s, side.w * 0.6, 4.0 * s), 2.0 * s, tint);
    }
    p.restore(old);
}
