//! Text mode: the capture's words can be selected, its codes read, and what looks sensitive
//! reviewed and redacted. The panel at the right is the review; the bar under the picture takes
//! the dock's place while the mode is on.

use mdshared_ui::check::{Tick, draw_tick};
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::segments::{Segment, UNDERLINE_H, UnderlineState, draw_segments_underline, underline_width};

use super::content::{ENTRIES, INVOICE, invoice_at as at};
use super::ds::*;
use super::editor::{self, Bar, Deliver};
use super::shell::{self, I_TEXT_SCAN, Title};

/// The review panel's width; under [`PANEL_FROM`] of card width it is a sheet over the stage's
/// bottom instead.
pub const PANEL_W: f32 = 288.0;
pub const PANEL_FROM: f32 = 760.0;

const I_QR: &str = "M2.5 2.5h4v4h-4zM9.5 2.5h4v4h-4zM2.5 9.5h4v4h-4zM9.5 9.5h1.5v1.5H9.5zM12 12h1.5v1.5H12zM12 9.5h1.5M9.5 12v1.5";

fn section(p: &mut Painter, cx: &Cx, x: f32, y: f32, w: f32, name: &str, count: &str) -> f32 {
    let pal = cx.pal;
    let nw = p.text(Face::Semibold, T_BODY, x, y + 10.0, name, pal.text, w);
    if !count.is_empty() {
        let cw = p.measure(Face::Semibold, T_MICRO, count) + 12.0;
        let c = Rect::new(x + nw + 8.0, y + 1.0, cw.max(20.0), 18.0);
        p.rbox(c, 9.0, mix(card(pal), pal.text, 0.09));
        p.text_center(Face::Semibold, T_MICRO, c, count, pal.muted);
    }
    y + 28.0
}

const FOUND: [(&str, &str); 3] = [("Bank account", "NL00 EXMP 0123 4567 89"), ("E-mail address", "accounts@cinder-rye.example"), ("Telephone number", "+31 20 555 0142")];

/// The pieces that look sensitive, a row each, and the button that redacts the ticked ones.
/// Returns the y after the button.
fn sensitive(p: &mut Painter, cx: &Cx, x: f32, mut y: f32, w: f32) -> f32 {
    let pal = cx.pal;
    for (i, (kind, value)) in FOUND.iter().enumerate() {
        let row = Rect::new(x - S2, y, w + 2.0 * S2, 44.0);
        if i == 1 {
            p.rbox(row, R_CONTROL, mix(card(pal), pal.text, 0.05));
        }
        draw_tick(p, pal, Rect::new(x, row.cy() - 9.0, 18.0, 18.0), Tick { on: true, enabled: true, focused: false });
        p.text(Face::Ui, T_BODY, x + 28.0, row.y + 14.0, kind, pal.text, w - 28.0);
        p.text(Face::Mono, T_MICRO, x + 28.0, row.y + 31.0, value, pal.muted, w - 28.0);
        y += 44.0;
    }
    y += S2;
    let b = Rect::new(x, y, w.min(256.0), button::HEIGHT);
    button::draw_with_icon(p, pal, b, Some(mdcap_draw::icons::REDACT), "Redact 3", Kind::Secondary, button::Look::default());
    b.bottom()
}

/// A code that was read: its kind, its content in full, and what can be done with it.
fn codes(p: &mut Painter, cx: &Cx, x: f32, y: f32, w: f32) -> f32 {
    let pal = cx.pal;
    p.icon(I_QR, 16.0, x + 9.0, y + 14.0, pal.muted);
    p.text(Face::Ui, T_BODY, x + 28.0, y + 14.0, "QR code · link", pal.text, w - 28.0);
    p.text(Face::Mono, T_MICRO, x + 28.0, y + 31.0, "https://pay.cinder-rye.example/i/2041", pal.muted, w - 28.0);
    let a = btn_left(p, pal, x + 20.0, y + 44.0 + S1 + 16.0, Some(glyph::COPY), "Copy", Kind::Subtle, St::Rest);
    btn_left(p, pal, a.right() + S1, a.cy(), Some(glyph::GLOBE), "Open link", Kind::Subtle, St::Rest);
    a.bottom()
}

const WORDS: &str = "Cinder & Rye\nInvoice 2041\nIssued 21 December 2026\n\nBILLED TO\nHalden Works\n14 Quarry Row, Alder Quay\n\nSourdough, large  40  220.00\nRye loaf  25  112.50\nSeeded rolls, dozen  12  86.40\nDelivery, weekly  4  48.00\n\nTotal  € 466.90\n\nPAY TO\nNL00 EXMP 0123 4567 89\n\nQUESTIONS\naccounts@cinder-rye.example\n+31 20 555 0142\n\nThank you. Payment is due within 14 days.";

/// The words that were read, in reading order, down to `bottom`: the two selected lines carry
/// the selection, as in the picture.
fn words(p: &mut Painter, cx: &Cx, x: f32, y: f32, w: f32, bottom: f32) {
    let pal = cx.pal;
    let old = p.clip(Rect::new(x - 4.0, y, w + 8.0, bottom - y));
    for (i, line) in WORDS.lines().enumerate() {
        let cy = y + 9.0 + i as f32 * 18.0;
        if cy - 9.0 > bottom {
            break;
        }
        if i == 5 || i == 6 {
            let lw = p.measure(Face::Ui, T_META, line);
            p.fill_a(Rect::new(x - 2.0, cy - 9.0, lw + 4.0, 18.0), pal.selection, 0.38);
        }
        p.text(Face::Ui, T_META, x, cy, line, if i == 5 || i == 6 { pal.text } else { pal.muted }, w);
    }
    p.restore(old);
}

/// The review panel at the card's right: what looks sensitive, the codes, and the words, which
/// take all the room that is left.
fn panel(p: &mut Painter, cx: &Cx, r: Rect) {
    let pal = cx.pal;
    p.fill(r, card(pal));
    vline(p, pal.line, r.x, r.y, r.h);
    let x = r.x + S4;
    let w = r.w - 2.0 * S4;
    let mut y = section(p, cx, x, r.y + S4, w, "Looks sensitive", "3");
    y = sensitive(p, cx, x, y, w) + S4;
    hline(p, pal.line, x, y, w);
    y = section(p, cx, x, y + S4, w, "Codes", "1");
    y = codes(p, cx, x, y, w) + S3;
    hline(p, pal.line, x, y, w);
    y = section(p, cx, x, y + S4, w, "Text", "");
    p.text_right(Face::Ui, T_META, r.right() - S4, y - 18.0, "126 words", pal.muted);
    words(p, cx, x, y, w, r.bottom());
}

/// Under 760 of card width the review is a sheet across the stage's bottom: one section at a
/// time under tabs, with Copy text and Close in the tabs' row (there is no floating bar then).
fn sheet(p: &mut Painter, cx: &Cx, r: Rect) {
    let pal = cx.pal;
    p.fill(r, card(pal));
    hline(p, pal.line, r.x, r.y, r.w);
    let tabs = [Segment::new("Sensitive").with_count(3), Segment::new("Codes").with_count(1), Segment::new("Text")];
    let cy = r.y + UNDERLINE_H / 2.0;
    let close = Rect::new(r.right() - S2 - 32.0, cy - 16.0, 32.0, 32.0);
    icon_btn(p, pal, close, glyph::CLOSE, St::Rest);
    let copy = btn_right(p, pal, close.x - S1, cy, Some(glyph::COPY), "Copy text", Kind::Primary, St::Rest);
    let tw = underline_width(p, &tabs).min(copy.x - S2 - r.x - S2);
    draw_segments_underline(p, pal, Rect::new(r.x + S2, r.y, tw, UNDERLINE_H), &tabs, UnderlineState { selected: Some(0), ..Default::default() });
    hline(p, pal.line, r.x, r.y + UNDERLINE_H, r.w);
    let old = p.clip(Rect::new(r.x, r.y + UNDERLINE_H + 1.0, r.w, r.h - UNDERLINE_H - 1.0));
    // Two columns when there is room: the rows at the left, the button at the right.
    let x = r.x + S4;
    let y = r.y + UNDERLINE_H + S2;
    sensitive(p, cx, x, y, (r.w - 2.0 * S4).min(420.0));
    p.restore(old);
}

/// The bar that takes the dock's place in text mode. Copy text is the screen's primary button
/// while the mode is on (the command bar's Copy steps back to a secondary).
fn text_bar(p: &mut Painter, cx: &Cx, stage: Rect) {
    let pal = cx.pal;
    let lang = "English";
    let lw = p.measure(Face::Ui, T_BODY, lang);
    let sel = button::width(p, "Select all", Kind::Subtle);
    let copy = button::width_with_icon(p, "Copy text", Kind::Primary);
    let w = 6.0 + 32.0 + lw + 22.0 + 9.0 + 4.0 + sel + 4.0 + copy + 4.0 + 9.0 + 32.0 + 6.0;
    let r = Rect::new((stage.cx() - w / 2.0).round(), stage.bottom() - S4 - editor::DOCK_H, w, editor::DOCK_H);
    floating(p, pal, r, R_DOCK);
    let cy = r.cy();
    let mut x = r.x + 6.0;
    p.icon(I_TEXT_SCAN, 16.0, x + 16.0, cy, pal.muted);
    x += 32.0;
    p.text(Face::Ui, T_BODY, x, cy, lang, pal.text, lw + 2.0);
    p.icon(glyph::DOWN, 12.0, x + lw + 10.0, cy, pal.muted);
    x += lw + 22.0;
    vline(p, pal.popup_line, x + 4.0, r.y + 12.0, r.h - 24.0);
    x += 9.0 + 4.0;
    let a = btn_left(p, pal, x, cy, None, "Select all", Kind::Subtle, St::Rest);
    let b = btn_left(p, pal, a.right() + 4.0, cy, Some(glyph::COPY), "Copy text", Kind::Primary, St::Rest);
    x = b.right() + 4.0;
    vline(p, pal.popup_line, x + 4.0, r.y + 12.0, r.h - 24.0);
    x += 9.0;
    icon_btn(p, pal, Rect::new(x, cy - 16.0, 32.0, 32.0), glyph::CLOSE, St::Rest);
}

pub fn text_mode(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    shell::title(p, cx, Title::default());
    let left = if cx.w >= editor::STRIP_FROM { STRIP_W } else { 0.0 };
    if left > 0.0 {
        shell::strip(p, cx, INVOICE, None);
    }
    let card = shell::card(p, cx, left);
    let e = &ENTRIES[INVOICE];
    let bar = Bar {
        title: e.title,
        meta: editor::meta(INVOICE, cx.w),
        state: "Saved",
        starred: false,
        text_on: true,
        deliver: Deliver::Ready,
        more_open: false,
        shot: INVOICE,
    };
    editor::command_bar(p, cx, card, &bar);
    let full = editor::stage_rect(card);
    let side = card.w >= PANEL_FROM;
    let sheet_h = (full.h * 0.46).round().clamp(180.0, 238.0);
    let stage = if side { Rect::new(full.x, full.y, full.w - PANEL_W, full.h) } else { Rect::new(full.x, full.y, full.w, full.h - sheet_h) };
    p.fill(stage, super::ds::stage(pal));
    let pic = editor::fit(stage, e.aspect(), 880.0, if side { 76.0 } else { S6 });
    lift(p, pal, pic);
    cx.shots.draw(p, INVOICE, pic, 0.0);
    let s = pic.w / at::SIZE.0;
    let line = |x: f32, cy: f32, w: f32| Rect::new(pic.x + (x - 3.0) * s, pic.y + (cy - 9.0) * s, (w + 6.0) * s, 18.0 * s);
    // The selection: two lines dragged across.
    for (x, cy, w) in at::BILLED {
        p.fill_a(line(x, cy, w), pal.selection, 0.38);
    }
    // What looks sensitive: an amber outline each; the one pointed at in the panel is filled.
    for (i, (x, cy, w)) in [at::IBAN, at::MAIL, at::PHONE].into_iter().enumerate() {
        let r = line(x, cy, w);
        p.rbox_a(r, 3.0, AMBER, if i == 1 { 0.34 } else { 0.16 });
        p.frame_dashed(r, 3.0, 1.5, 1000.0, 0.0, AMBER_DEEP);
    }
    // The code: outlined in the accent, with its kind.
    let (qx, qy, qs) = at::QR;
    let q = Rect::new(pic.x + (qx - 5.0) * s, pic.y + (qy - 5.0) * s, (qs + 10.0) * s, (qs + 10.0) * s);
    let ring = if pal.dark { ACCENT_LIGHT } else { pal.accent };
    p.frame_dashed(q, 5.0, 2.0, 1000.0, 0.0, ring);
    let tag = Rect::new(q.x, q.y - 22.0, 34.0, 18.0);
    p.rbox(tag, R_SMALL, ring);
    p.text_center(Face::Semibold, T_MICRO, tag, "QR", WHITE);
    if side {
        text_bar(p, cx, stage);
        editor::zoom(p, pal, stage, &format!("{:.0}%", pic.w / 880.0 * 100.0));
        panel(p, cx, Rect::new(stage.right(), full.y, PANEL_W, full.h));
    } else {
        sheet(p, cx, Rect::new(full.x, stage.bottom(), full.w, sheet_h));
    }
}
