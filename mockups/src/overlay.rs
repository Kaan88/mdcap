//! The screens that sit on the desktop: the frozen overlay while aiming and while annotating, the
//! recording frame and its bar, the tray menu, a pin and the notice pill.

use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, mix, rgb};
use mdshared_ui::glyph;
use mdshared_ui::menu::{Item, Menu};
use mdshared_ui::overlay::draw_dialog_button;
use mdshared_ui::segments::{self, SEGMENT_H, draw_selector};
use mdshared_ui::theme::Palette;

use crate::kit::*;

/// The annotation tools in the order of the bar; the pen and the magnifier use toolkit icons.
pub const TOOLS: [&str; 14] = [
    I_ARROW,
    I_LINE,
    I_RECT,
    I_ELLIPSE,
    glyph::EDIT,
    I_MARKER,
    I_TEXT,
    I_STEP,
    I_CALLOUT,
    I_REDACT,
    I_SPOT,
    glyph::ZOOM,
    I_RULER,
    I_EYEDROP,
];

const FULL: Rect = Rect::new(0.0, 0.0, DESK_W, DESK_H);

/// The mouse pointer, its tip at `(x, y)`.
fn pointer(p: &mut Painter, x: f32, y: f32) {
    let shape = [
        (0.0, 0.0),
        (0.0, 17.0),
        (4.6, 13.2),
        (7.8, 20.0),
        (10.4, 18.8),
        (7.3, 12.2),
        (12.6, 12.2),
    ];
    let at: Vec<(f32, f32)> = shape.iter().map(|&(dx, dy)| (x + dx, y + dy)).collect();
    p.polygon(&at, WHITE);
    p.stroke_path(&Path::polygon(&at), 1.0, BLACK, 1.0);
}

/// A dark plate with light text, for sizes and positions over the picture.
fn plate(p: &mut Painter, x: f32, y: f32, text: &str) -> Rect {
    let w = p.measure(Face::Semibold, 12.0, text) + 16.0;
    let r = Rect::new(x, y, w, 22.0);
    p.rbox_a(r, 4.0, rgb(0x16181C), 0.92);
    p.text_center(Face::Semibold, 12.0, r, text, WHITE);
    r
}

pub fn aim(p: &mut Painter, pal: &Palette) {
    desktop(p, pal);
    p.fill_a(FULL, BLACK, 0.42);
    // The window under the pointer is shown undimmed and outlined.
    let old = p.clip(BROWSER);
    desktop(p, pal);
    p.restore(old);
    outline(p, BROWSER.inset(-2.0), 2.0, pal.accent);
    plate(p, BROWSER.x - 2.0, BROWSER.y - 28.0, "Edge - Pull requests   900 x 600");

    // The crosshair and the pointer's position.
    let (px, py) = (1178.0, 444.0);
    let one = p.px();
    // Two lines side by side, light and dark, so the crosshair shows over any picture.
    p.fill_a(Rect::new(0.0, py, DESK_W, one), WHITE, 0.85);
    p.fill_a(Rect::new(0.0, py + one, DESK_W, one), BLACK, 0.55);
    p.fill_a(Rect::new(px, 0.0, one, DESK_H), WHITE, 0.85);
    p.fill_a(Rect::new(px + one, 0.0, one, DESK_H), BLACK, 0.55);
    pointer(p, px, py);

    // The loupe: enlarged pixels with a grid, the colour under the centre, the position.
    const CELL: f32 = 12.0;
    const N: usize = 11;
    let side = CELL * N as f32;
    let card = Rect::new(px + 30.0, py + 30.0, side + 12.0, side + 62.0);
    panel(p, pal, card, 8.0);
    let grid = Rect::new(card.x + 6.0, card.y + 6.0, side, side);
    let green = rgb(0x2DA44E);
    for j in 0..N {
        for i in 0..N {
            // Made-up pixels: the edge of the green button over the page, with a soft corner.
            let inside = i >= 4 && j >= 3;
            let corner = i == 4 && j == 3;
            let c = if corner {
                mix(pal.page, green, 0.45)
            } else if inside {
                if (i == 7 || i == 8) && (5..9).contains(&j) { WHITE } else { green }
            } else {
                pal.page
            };
            p.fill(
                Rect::new(grid.x + i as f32 * CELL, grid.y + j as f32 * CELL, CELL, CELL),
                c,
            );
        }
    }
    for k in 1..N {
        let t = k as f32 * CELL;
        p.fill_a(Rect::new(grid.x + t, grid.y, one, side), BLACK, 0.18);
        p.fill_a(Rect::new(grid.x, grid.y + t, side, one), BLACK, 0.18);
    }
    let mid = Rect::new(grid.x + 5.0 * CELL, grid.y + 5.0 * CELL, CELL, CELL);
    outline(p, mid.inset(-1.0), 1.0, WHITE);
    outline(p, mid.inset(-2.0), 1.0, BLACK);
    let ty = grid.bottom() + 16.0;
    dot(p, card.x + 14.0, ty, 6.0, green);
    p.text(Face::Semibold, 12.5, card.x + 26.0, ty, "#2DA44E", pal.text, 80.0);
    p.text_right(Face::Ui, 12.0, card.right() - 8.0, ty, "45 164 78", pal.muted);
    p.text(Face::Ui, 12.0, card.x + 8.0, ty + 22.0, "1178, 444", pal.muted, 70.0);
    p.text_right(Face::Ui, 12.0, card.right() - 8.0, ty + 22.0, "C copies", pal.faint);

    // What the keys do, at the foot.
    let hint = "Drag a rectangle   Click the outlined window   Wheel: parts inside   Tab: live   Esc: close";
    let w = p.measure(Face::Ui, 12.5, hint) + 32.0;
    let r = Rect::new((DESK_W - w) / 2.0, DESK_H - TASKBAR_H - 54.0, w, 32.0);
    p.rbox_a(r, 16.0, rgb(0x16181C), 0.9);
    p.text_center(Face::Ui, 12.5, r, hint, WHITE);
}

/// The selection's frame and its eight handles.
fn selection_frame(p: &mut Painter, pal: &Palette, r: Rect) {
    outline(p, r.inset(-1.0), 1.0, pal.accent);
    let xs = [r.x, r.cx(), r.right()];
    let ys = [r.y, r.cy(), r.bottom()];
    for (j, &y) in ys.iter().enumerate() {
        for (i, &x) in xs.iter().enumerate() {
            if i == 1 && j == 1 {
                continue;
            }
            p.frame(Rect::new(x - 4.0, y - 4.0, 8.0, 8.0), 2.0, WHITE, pal.accent);
        }
    }
}

/// The row of the chosen tool's options: colours, widths, the arrow's shape.
fn options_row(p: &mut Painter, pal: &Palette, x: f32, y: f32) {
    let labels = ["Straight", "Curved"];
    let seg_w = segments::bar_width(p, &labels);
    let w = 8.0 + 7.0 * 28.0 + 12.0 + 3.0 * 36.0 + 12.0 + seg_w + 8.0;
    let r = Rect::new(x, y, w, 40.0);
    panel(p, pal, r, 8.0);
    let cy = r.cy();
    let colours: [Rgb; 6] = [RED, AMBER, rgb(0x2DA44E), rgb(0x0F6CBD), WHITE, rgb(0x16181C)];
    let mut cx = r.x + 8.0 + 14.0;
    for (i, c) in colours.into_iter().enumerate() {
        if i == 0 {
            dot(p, cx, cy, 12.0, pal.accent);
            dot(p, cx, cy, 10.5, pal.popup);
        }
        dot(p, cx, cy, 8.0, pal.popup_line);
        dot(p, cx, cy, 7.0, c);
        cx += 28.0;
    }
    // The last swatch opens the colour picker.
    p.ring(cx, cy, 7.5, 1.5, pal.muted, 1.0);
    p.icon(glyph::PLUS, 10.0, cx, cy, pal.muted);
    cx += 14.0 + 6.0;
    divider_v(p, pal, cx, r.y + 9.0, 22.0);
    cx += 6.0;
    for (i, width) in [2.0_f32, 4.0, 8.0].into_iter().enumerate() {
        let b = Rect::new(cx + 2.0, r.y + 5.0, 32.0, 30.0);
        if i == 1 {
            p.rbox(b, 5.0, mix(pal.popup, pal.accent, 0.22));
        }
        let ink = if i == 1 { pal.accent } else { pal.text };
        p.rbox(Rect::new(b.x + 7.0, cy - width / 2.0, 18.0, width), width / 2.0, ink);
        cx += 36.0;
    }
    cx += 6.0;
    divider_v(p, pal, cx, r.y + 9.0, 22.0);
    cx += 6.0;
    let seg = Rect::new(cx, cy - SEGMENT_H / 2.0, seg_w, SEGMENT_H);
    draw_selector(p, pal, seg, &labels, Some(0), None);
}

/// The bar: tools at the left, Text, Pin, Save and Copy at the right.
fn tool_bar(p: &mut Painter, pal: &Palette, r: Rect) {
    panel(p, pal, r, 8.0);
    let mut x = r.x + 6.0;
    for (i, icon) in TOOLS.iter().enumerate() {
        icon_btn(p, pal, Rect::new(x, r.y + 6.0, 32.0, 32.0), icon, i == 0);
        x += 32.0;
    }
    divider_v(p, pal, x + 5.0, r.y + 10.0, 24.0);

    let copy = Rect::new(r.right() - 6.0 - 84.0, r.y + 6.0, 84.0, 32.0);
    draw_dialog_button(p, pal, copy, "Copy", true, false, false);
    // The three plain actions, laid from the Copy button leftwards.
    let actions = [(I_OCR, "Text"), (glyph::PIN, "Pin"), (glyph::SAVE, "Save")];
    let mut right = copy.x - 8.0;
    for &(icon, label) in actions.iter().rev() {
        let w = 28.0 + p.measure(Face::Ui, 13.0, label) + 10.0;
        right -= w;
        label_btn(p, pal, right, r.cy(), icon, label);
    }
}

pub fn annotate(p: &mut Painter, pal: &Palette) {
    desktop(p, pal);
    p.fill_a(FULL, BLACK, 0.5);
    // The selection is the bright hole: the same desktop, drawn again inside it.
    let old = p.clip(SEL);
    desktop(p, pal);
    annotations(p, pal);
    p.restore(old);
    selection_frame(p, pal, SEL);
    plate(p, SEL.x - 1.0, SEL.y - 30.0, "812 x 460");

    options_row(p, pal, SEL.x, SEL.bottom() + 12.0);
    tool_bar(p, pal, Rect::new(SEL.x, SEL.bottom() + 12.0 + 40.0 + 6.0, SEL.w, 44.0));
    pointer(p, SEL.x + 724.0, SEL.y + 252.0);
}

pub fn recording(p: &mut Painter, pal: &Palette) {
    desktop(p, pal);
    let region = Rect::new(220.0, 64.0, 1280.0, 720.0);
    p.frame_dashed(region.inset(-3.0), 0.0, 2.0, 8.0, 5.0, RED);

    let bar = Rect::new(region.x - 3.0, region.bottom() + 10.0, 548.0, 44.0);
    panel(p, pal, bar, 8.0);
    let cy = bar.cy();
    dot(p, bar.x + 20.0, cy, 6.0, RED);
    let mut x = bar.x + 36.0;
    x += p.text(Face::Semibold, 15.0, x, cy, "00:12", pal.text, 80.0) + 14.0;
    divider_v(p, pal, x, bar.y + 10.0, 24.0);
    x += 14.0;
    for part in ["1280 x 720", "60 fps", "AV1", "12 MB"] {
        x += p.text(Face::Ui, 12.5, x, cy, part, pal.muted, 120.0) + 14.0;
    }
    // Sound is arriving: a small level mark.
    p.icon(I_SOUND, 14.0, x + 6.0, cy, pal.muted);
    x += 20.0;
    for (i, h) in [6.0_f32, 12.0, 16.0, 9.0, 4.0].into_iter().enumerate() {
        let c = if i < 3 { rgb(0x2DA44E) } else { pal.faint };
        p.rbox(Rect::new(x + i as f32 * 5.0, cy - h / 2.0, 3.0, h), 1.5, c);
    }
    x += 34.0;
    divider_v(p, pal, x, bar.y + 10.0, 24.0);
    let right = bar.right() - 6.0;
    icon_btn(p, pal, Rect::new(right - 96.0, bar.y + 6.0, 32.0, 32.0), glyph::PAUSE, false);
    let stop = Rect::new(right - 64.0, bar.y + 6.0, 32.0, 32.0);
    p.rbox(stop, 5.0, mix(pal.popup, RED, 0.2));
    p.rbox(Rect::new(stop.cx() - 5.0, stop.cy() - 5.0, 10.0, 10.0), 2.0, RED);
    icon_btn(p, pal, Rect::new(right - 32.0, bar.y + 6.0, 32.0, 32.0), glyph::DELETE, false);
}

pub fn tray_menu(p: &mut Painter, pal: &Palette, w: f32, h: f32) {
    let cam = bare_desktop(p, pal, w, h);
    p.rbox_a(cam, 5.0, pal.text, 0.12);
    p.icon(I_CAMERA, 16.0, cam.cx(), cam.cy(), pal.text);
    // `sep` puts the line above its item, so it goes on the first item of each group.
    let items = vec![
        Item::new(0, "Capture a region").icon(I_CROP).hint("PrtSc"),
        Item::new(1, "Capture after 5 seconds").icon(glyph::CLOCK),
        Item::new(2, "Record").icon(glyph::RECORD).hint("Win+Shift+R").sep(),
        Item::new(3, "Open mdcap").icon(glyph::IMAGE).sep(),
        Item::new(4, "14:02  Edge - Pull requests"),
        Item::new(5, "13:40  mdedit - chrome.rs"),
        Item::new(6, "11:15  Recording, 0:12"),
        Item::new(7, "Close 2 pins").icon(glyph::PIN).sep(),
        Item::new(8, "Pause hotkeys").checked(false),
        Item::new(9, "Settings").icon(glyph::GEAR).sep(),
        Item::new(10, "Quit").icon(glyph::POWER),
    ];
    let mut menu = Menu::new(items, cam.x, cam.y, false).around(cam);
    menu.draw_in(p, pal, Rect::new(0.0, 0.0, w, h - TASKBAR_H));
}

pub fn pin_and_notice(p: &mut Painter, pal: &Palette) {
    desktop(p, pal);
    // A pinned capture: a thin frame, a shadow, nothing else.
    let pin = Rect::new(118.0, 548.0, 452.0, 264.0);
    p.shadow(pin.inset(-1.0), 2.0, pal.dark);
    capture_piece(p, pal, pin.x, pin.y, pin.w, pin.h, true);
    outline(p, pin.inset(-1.0), 1.0, pal.accent);

    // The notice after a copy.
    let text = "Copied";
    let size = "812 x 460";
    let w = 44.0 + p.measure(Face::Semibold, 13.0, text) + 10.0 + p.measure(Face::Ui, 12.5, size) + 18.0;
    let r = Rect::new((DESK_W - w) / 2.0, DESK_H - TASKBAR_H - 64.0, w, 38.0);
    panel(p, pal, r, 19.0);
    p.icon(glyph::CHECK, 15.0, r.x + 22.0, r.cy(), rgb(0x2DA44E));
    let x = r.x + 40.0;
    let used = p.text(Face::Semibold, 13.0, x, r.cy(), text, pal.text, 100.0);
    p.text(Face::Ui, 12.5, x + used + 10.0, r.cy(), size, pal.muted, 120.0);
}
