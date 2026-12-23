//! What stays on the desktop after a capture (`docs/ui-design-overlay.md`): the corner card of
//! the quiet flow, the notices, pins, and the tray menu.

use mdshared_ui::gfx::{Painter, Rect, Rgb, Shade, rgb};
use mdshared_ui::glyph;
use mdshared_ui::menu::{Item, Menu};
use mdshared_ui::overlay::Bubble;

use super::content::ENTRIES;
use super::desk::*;
use super::ds::*;
use super::overlay::I_POINTER;
use super::shell::{I_CAMERA, I_VIDEO};

/// A quick action over a picture: the library tile's.
fn quick(p: &mut Painter, r: Rect, icon: &str, hot: bool) {
    p.rbox_a(r, 6.0, PLATE, if hot { 0.94 } else { 0.76 });
    p.icon(icon, 14.0, r.cx(), r.cy(), WHITE);
}

pub const CARD_MAX: (f32, f32) = (232.0, 148.0);
pub const CARD_MARGIN: f32 = 16.0;

/// The corner card: the capture itself, small, at the lower right of the work area. At rest it
/// carries one tag; under the pointer, its actions.
fn corner_card(p: &mut Painter, cx: &Cx, entry: usize, bits: &[Bit], actions: Option<(&[&str], usize)>) -> Rect {
    let a = ENTRIES[entry].aspect();
    let (mut w, mut h) = (CARD_MAX.0, CARD_MAX.0 / a);
    if h > CARD_MAX.1 {
        h = CARD_MAX.1;
        w = h * a;
    }
    let r = Rect::new((WORK.right() - CARD_MARGIN - w).round(), (WORK.bottom() - CARD_MARGIN - h).round(), w.round(), h.round());
    p.soft_shadow(r, 6.0, &[Shade::new(0.0, 12.0, 32.0, 0.46), Shade::new(0.0, 2.0, 5.0, 0.34)], 1.0);
    p.rbox(r.inset(-1.0), 7.0, WHITE);
    p.rbox_a(r.inset(-2.0), 8.0, BLACK, 0.0);
    border(p, r.inset(-1.0), 1.0, BLACK, 0.30);
    cx.shots.draw(p, entry, r, 0.0);
    p.round_off(r, 6.0, WHITE);
    tag(p, r.x + 6.0, r.bottom() - 6.0 - TAG_H, bits);
    if let Some((icons, hot)) = actions {
        let mut x = r.right() - 6.0 - icons.len() as f32 * 30.0 + 4.0;
        for (i, icon) in icons.iter().enumerate() {
            quick(p, Rect::new(x, r.y + 6.0, 26.0, 26.0), icon, i == hot);
            x += 30.0;
        }
    }
    r
}

/// The quiet flow: the capture is copied and saved, and its card sits in the corner for three
/// seconds.
pub fn card_rest(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Web, None);
    corner_card(p, cx, 0, &[Bit::Icon(glyph::CHECK, FRAME), Bit::T("Copied"), Bit::Soft("Saved")], None);
}

/// The card under the pointer: it stays, and shows what can be done with it.
pub fn card_hover(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Web, None);
    let icons = [glyph::EDIT, glyph::PIN, glyph::DELETE, glyph::CLOSE];
    let r = corner_card(p, cx, 0, &[Bit::Icon(glyph::CHECK, FRAME), Bit::T("Copied"), Bit::Soft("Saved")], Some((&icons, 1)));
    let hot = Rect::new(r.right() - 6.0 - 4.0 * 30.0 + 4.0 + 30.0, r.y + 6.0, 26.0, 26.0);
    Bubble::tip(p, "Pin", Rect::new(hot.x, hot.y - 64.0, hot.w, hot.h), W, H).draw(p, pal);
    arrow_pointer(p, hot.cx() + 3.0, hot.cy() + 3.0);
}

/// A recording stopped with "Stop without opening": the same card, with the clip's length.
pub fn card_recording(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Video, None);
    let icons = [glyph::EDIT, glyph::FOLDER_OPEN, glyph::DELETE, glyph::CLOSE];
    let r = corner_card(p, cx, 2, &[Bit::Icon(glyph::PLAY, WHITE), Bit::T("0:41"), Bit::Soft("12 MB · Saved")], Some((&icons, 9)));
    arrow_pointer(p, r.x + 96.0, r.y + 70.0);
}

/// A notice: a pill near the pointer. `kind` 0 done, 1 waiting, 2 a problem (with its action).
fn notice(p: &mut Painter, x: f32, y: f32, kind: u8, main: &str, soft: &str, action: Option<&str>) -> Rect {
    let amber = rgb(0xFFC04D);
    let red = rgb(0xFF8589);
    let mut bits: Vec<Bit> = vec![match kind {
        0 => Bit::Icon(glyph::CHECK, FRAME),
        1 => Bit::Icon(glyph::CLOCK, amber),
        _ => Bit::Icon(glyph::WARN, red),
    }];
    bits.push(Bit::T(main));
    if !soft.is_empty() {
        bits.push(Bit::Soft(soft));
    }
    if let Some(a) = action {
        bits.push(Bit::Sep);
        bits.push(Bit::T(a));
    }
    let w = tag_width(p, &bits) + 10.0;
    let r = Rect::new(x, y, w, 32.0);
    p.soft_shadow(r, 16.0, &[Shade::new(0.0, 6.0, 18.0, 0.40)], 1.0);
    tag_h(p, x, y, 32.0, 16.0, &bits)
}

/// The notices, of which one shows at a time: after a copy, after a save, while the clipboard is
/// held by another program, and when something failed (that one stays and has its way out).
pub fn notices(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    let (x, y) = (d.content.x + 250.0, d.content.y + 120.0);
    arrow_pointer(p, x - 18.0, y - 14.0);
    notice(p, x, y, 0, "Copied", "780 × 352", None);
    notice(p, x, y + 48.0, 0, "Saved", "Pictures\\mdcap", Some("Show"));
    notice(p, x, y + 96.0, 1, "Clipboard is busy", "Trying again", None);
    notice(p, x, y + 144.0, 2, "Not saved", "The disk is full", Some("Save as…"));
    notice(p, x, y + 192.0, 0, "3 redacted", "", Some("Undo"));
    let _ = pal;
}

// ---- Pins --------------------------------------------------------------------------------------

/// A piece of a sample capture, as a pin: `src` in the capture's own coordinates, drawn at `at`.
fn piece(p: &mut Painter, cx: &Cx, entry: usize, full: (f32, f32), src: Rect, at: (f32, f32), zoom: f32) -> Rect {
    let r = Rect::new(at.0, at.1, src.w * zoom, src.h * zoom);
    let old = p.clip(r);
    cx.shots.draw(p, entry, Rect::new(r.x - src.x * zoom, r.y - src.y * zoom, full.0 * zoom, full.1 * zoom), 0.0);
    p.restore(old);
    r
}

fn pin_shadow(p: &mut Painter, r: Rect) {
    p.soft_shadow(r, 0.0, &[Shade::new(0.0, 10.0, 28.0, 0.42), Shade::new(0.0, 1.0, 3.0, 0.34)], 1.0);
}

/// Pins: one at rest, one under the pointer with its controls, one the mouse passes through.
pub fn pins(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Web, None);
    // At rest: the picture, a hairline and a shadow. Nothing else.
    let at = (96.0, 178.0);
    let src = Rect::new(552.0, 112.0, 244.0, 86.0);
    pin_shadow(p, Rect::new(at.0, at.1, src.w, src.h));
    let a = piece(p, cx, 0, (812.0, 460.0), src, at, 1.0);
    frame(p, a, 1.0, WHITE);

    // Passing the mouse through: no shadow, a dashed frame, half there, a lock at its corner.
    let at = (300.0, 560.0);
    let src = Rect::new(0.0, 96.0, 380.0, 150.0);
    let area = Rect::new(at.0 - 4.0, at.1 - 4.0, src.w + 8.0, src.h + 8.0);
    let under = p.snapshot(area);
    let c = piece(p, cx, 3, (440.0, 576.0), src, at, 1.0);
    p.fade(&under, 0.55);
    frame_dashed(p, c, 1.0, WHITE);
    tag(p, c.right() - 30.0, c.y + 6.0, &[Bit::Icon(glyph::LOCK, WHITE)]);

    // Under the pointer: the frame in the accent, the controls at the top right, the zoom.
    let at = (860.0, 300.0);
    let src = Rect::new(24.0, 206.0, 528.0, 232.0);
    let zoom = 0.8;
    pin_shadow(p, Rect::new(at.0, at.1, src.w * zoom, src.h * zoom));
    let b = piece(p, cx, 0, (812.0, 460.0), src, at, zoom);
    frame(p, b, 1.0, FRAME);
    let icons = [glyph::COPY, I_POINTER, glyph::MORE, glyph::CLOSE];
    let mut x = b.right() - 6.0 - icons.len() as f32 * 30.0 + 4.0;
    for (i, icon) in icons.iter().enumerate() {
        quick(p, Rect::new(x, b.y + 6.0, 26.0, 26.0), icon, i == 1);
        x += 30.0;
    }
    tag(p, b.x + 6.0, b.bottom() - 6.0 - TAG_H, &[Bit::T("80 %")]);
    let hot = Rect::new(b.right() - 6.0 - 4.0 * 30.0 + 4.0 + 30.0, b.y + 6.0, 26.0, 26.0);
    Bubble::tip(p, "Let the mouse through", hot, W, H).draw(p, pal);
    arrow_pointer(p, hot.cx() + 3.0, hot.cy() + 3.0);
}

// ---- The tray ----------------------------------------------------------------------------------

/// The tray menu. It is a native Windows menu; this is the toolkit's, to show the rows and
/// their order.
pub fn tray(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Web, None);
    let items = vec![
        Item::new(1u32, "Screenshot").hint("PrtSc").icon(I_CAMERA),
        Item::new(2, "Whole screen"),
        Item::new(3, "Screenshot in 3 seconds"),
        Item::new(4, "Last region again").hint("Ctrl+Shift+PrtSc"),
        Item::new(5, "Record").hint("Win+Shift+R").icon(I_VIDEO).sep(),
        Item::new(6, "Record the whole screen"),
        Item::new(7, "Open mdcap").sep(),
        Item::new(8, "Recent"),
        Item::new(9, "Pins"),
        Item::new(10, "Pause the keys").sep(),
        Item::new(11, "Settings").icon(glyph::GEAR),
        Item::new(12, "Quit mdcap").sep(),
    ];
    let mut menu = Menu::new(items.clone(), d.tray.right(), 100.0, true).submenu_rows([7, 8]);
    menu.place(p, W, H);
    // Over the taskbar, its bottom 8 above it, as Windows places a tray menu.
    let top = H - TASKBAR - 8.0 - menu.rect().h;
    let mut menu = Menu::new(items, d.tray.right(), top, true).submenu_rows([7, 8]);
    menu.place(p, W, H);
    menu.highlight(0);
    menu.draw(p, pal, W, H);
    let _: Rgb = BLACK;
}

/// The tray menu while a recording runs: Stop leads, the rest stays where it was.
pub fn tray_recording(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Video, Some("0:41"));
    frame(p, d.content, 2.0, RED);
    let items = vec![
        Item::new(1u32, "Stop recording").hint("Win+Shift+R").icon(glyph::STOP),
        Item::new(2, "Pause"),
        Item::new(3, "Discard…"),
        Item::new(4, "Screenshot").hint("PrtSc").icon(I_CAMERA).sep(),
        Item::new(7, "Open mdcap").sep(),
        Item::new(8, "Recent"),
        Item::new(9, "Pins"),
        Item::new(10, "Pause the keys").sep(),
        Item::new(11, "Settings").icon(glyph::GEAR),
        Item::new(12, "Quit mdcap").sep(),
    ];
    let mut menu = Menu::new(items.clone(), d.tray.right(), 100.0, true).submenu_rows([5, 6]);
    menu.place(p, W, H);
    // Over the taskbar, its bottom 8 above it, as Windows places a tray menu.
    let top = H - TASKBAR - 8.0 - menu.rect().h;
    let mut menu = Menu::new(items, d.tray.right(), top, true).submenu_rows([5, 6]);
    menu.place(p, W, H);
    menu.highlight(0);
    menu.draw(p, pal, W, H);
}
