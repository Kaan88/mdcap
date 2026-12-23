//! Foundations: the palette, the surfaces, the type scale, the spacing grid and the small parts
//! every screen shares. `docs/ui-design.md` ("Foundations") is written from this file.

use mdshared_ui::controls::button::{self, IconTint, Kind};
use mdshared_ui::controls::icon_button;
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, Shade, mix, rgb};
use mdshared_ui::theme::{DARK, LIGHT, Palette};
use mdshared_ui::tokens;

use super::content::Shots;

/// What a screen is drawn with.
pub struct Cx<'a> {
    pub pal: &'a Palette,
    pub shots: &'a Shots,
    pub w: f32,
    pub h: f32,
}

// ---- Colour -----------------------------------------------------------------------------------

/// mdcap's accent is its logo's teal (`packaging/logo/mdcap-master.png`, ground #17758A), as
/// mdmail's orange is its icon's. Light: the logo's teal a step deeper, so that it reads as text
/// on the card (5.6:1 on #FBFBFB, 4.8:1 on the chrome #E9E9E9) and white reads on it (5.8:1).
/// Dark: the same hue lifted (7.3:1 on #202020, 6.5:1 on the chrome #2E2E2E; black on it 10:1).
/// Both pass `tokens::accented` unchanged. The logo's amber is the star's and nothing else's.
pub const ACCENT_LIGHT: Rgb = rgb(0x136F84);
pub const ACCENT_DARK: Rgb = rgb(0x56C2D6);
/// The logo's own ground, for a place that shows the brand and not a control.
pub const LOGO_TEAL: Rgb = rgb(0x17758A);

pub fn palette(dark: bool) -> Palette {
    if dark {
        tokens::accented(&DARK, ACCENT_DARK)
    } else {
        tokens::accented(&LIGHT, ACCENT_LIGHT)
    }
}

pub const WHITE: Rgb = [255, 255, 255];
pub const BLACK: Rgb = [0, 0, 0];
/// Recording, and the default annotation colour.
pub const RED: Rgb = rgb(0xE5484D);
/// A star: the amber of the logo's centre (#FFB020), a little deeper so it holds on white.
pub const AMBER: Rgb = rgb(0xF2A31B);
/// The outline of text that looks sensitive: an amber that keeps 3:1 on a white capture.
pub const AMBER_DEEP: Rgb = rgb(0xC27A00);

/// The window's ground: the title row and the left column (Mica behind it when active).
pub fn chrome(pal: &Palette) -> Rgb {
    pal.title
}
/// The content card.
pub fn card(pal: &Palette) -> Rgb {
    pal.page
}
/// The well a capture lies in: the card darkened, so that a white capture and a black one both
/// stand out of it.
pub fn stage(pal: &Palette) -> Rgb {
    if pal.dark { mix(pal.page, BLACK, 0.34) } else { mix(pal.page, BLACK, 0.085) }
}
/// A hairline on the stage and round a capture.
pub fn hairline(pal: &Palette) -> Rgb {
    if pal.dark { mix(pal.page, WHITE, 0.13) } else { mix(pal.page, BLACK, 0.16) }
}
/// The tint of a chosen tool or a chosen row on a popup or card.
pub fn tint(pal: &Palette, ground: Rgb) -> Rgb {
    mix(ground, pal.accent, if pal.dark { 0.24 } else { 0.14 })
}

// ---- The logo --------------------------------------------------------------------------------

static LOGO_PNG: &[u8] = include_bytes!("../../../packaging/logo/mdcap-128.png");

/// The application's logo (the packaged icon: teal ground, white aperture, amber centre), `size`
/// wide, centred on `(cx, cy)`. The application draws its icon resource the same way; nothing is
/// redrawn by hand, so the title row and the taskbar show one mark.
pub fn logo(p: &mut Painter, cx: f32, cy: f32, size: f32) {
    use std::sync::OnceLock;
    static PIXELS: OnceLock<Option<(Vec<u8>, u32, u32)>> = OnceLock::new();
    if let Some((rgba, w, h)) = PIXELS.get_or_init(|| mdshared_text::decode_png_rgba(LOGO_PNG)) {
        p.image(rgba, *w, *h, Rect::new(cx - size / 2.0, cy - size / 2.0, size, size), 0.0, 1.0);
    }
}

// ---- Type scale -------------------------------------------------------------------------------

/// Plates, key hints, day labels in the strip.
pub const T_MICRO: f32 = 11.0;
/// Second lines, counts, captions.
pub const T_META: f32 = 12.0;
/// Controls, rows, body.
pub const T_BODY: f32 = 13.0;
/// A capture's title, a group's name, a card's heading.
pub const T_STRONG: f32 = 14.0;
/// A page's title.
pub const T_TITLE: f32 = 20.0;

// ---- Spacing (a 4 px grid) and sizes -----------------------------------------------------------

pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
pub const S6: f32 = 24.0;
pub const S8: f32 = 32.0;

/// Radii: marks and thumbnails, controls (the toolkit's own), cards and floating panels.
pub const R_SMALL: f32 = 4.0;
pub const R_CONTROL: f32 = button::RADIUS;
pub const R_CARD: f32 = 8.0;
pub const R_DOCK: f32 = 10.0;

pub const TITLE_H: f32 = 40.0;
pub const BAR_H: f32 = 48.0;
/// The header of a page of the card (the Library's, a Settings page's): its height, and the
/// title's centre line in it. One measure for both, so the two titles stand at one place.
pub const HEAD_H: f32 = 60.0;
pub const HEAD_CY: f32 = 32.0;
pub const STRIP_W: f32 = 128.0;
pub const SIDE_W: f32 = 208.0;

// ---- Small parts ------------------------------------------------------------------------------

pub fn hline(p: &mut Painter, c: Rgb, x: f32, y: f32, w: f32) {
    let px = p.px();
    p.fill(Rect::new(x, y, w, px), c);
}
pub fn vline(p: &mut Painter, c: Rgb, x: f32, y: f32, h: f32) {
    let px = p.px();
    p.fill(Rect::new(x, y, px, h), c);
}

pub fn dot(p: &mut Painter, cx: f32, cy: f32, radius: f32, c: Rgb) {
    p.rbox(Rect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0), radius, c);
}

/// A floating panel (the dock, a flyout): the popup colours, an edge and the soft shadow.
pub fn floating(p: &mut Painter, pal: &Palette, r: Rect, radius: f32) {
    let k = if pal.dark { 0.9 } else { 0.42 };
    p.soft_shadow(r, radius, &[Shade::new(0.0, 6.0, 18.0, 0.42), Shade::new(0.0, 1.0, 3.0, 0.30)], k);
    p.frame(r, radius, pal.popup, pal.popup_line);
}

/// The shadow and hairline of a capture lying on the stage.
pub fn lift(p: &mut Painter, pal: &Palette, r: Rect) {
    let k = if pal.dark { 1.0 } else { 0.5 };
    p.soft_shadow(r, 0.0, &[Shade::new(0.0, 8.0, 28.0, 0.38), Shade::new(0.0, 1.0, 2.0, 0.30)], k);
    p.fill(r.inset(-p.px()), hairline(pal));
}

/// The toolkit's icon button, subtle, with states.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum St {
    #[default]
    Rest,
    Hover,
    Open,
    Off,
}

fn look(st: St) -> button::Look {
    button::Look {
        hovered: st == St::Hover,
        open: st == St::Open,
        disabled: st == St::Off,
        ..Default::default()
    }
}

pub fn icon_btn(p: &mut Painter, pal: &Palette, r: Rect, icon: &str, st: St) {
    if st == St::Off {
        // The toolkit's disabled icon button is a framed box; in a bar a faint glyph alone reads
        // better (see the document, "What the toolkit lacks").
        p.icon(icon, 16.0, r.cx(), r.cy(), pal.faint);
        return;
    }
    icon_button::draw_tinted(p, pal, r, icon, look(st), IconTint::Ink);
}

/// A toggled icon button: the tint of the accent and the icon in the accent.
pub fn icon_on(p: &mut Painter, pal: &Palette, r: Rect, icon: &str, ground: Rgb) {
    p.rbox(r, R_CONTROL, tint(pal, ground));
    p.icon(icon, 16.0, r.cx(), r.cy(), pal.accent);
}

/// The toolkit's button with a leading icon. Returns its rectangle; `right` is its right edge.
pub fn btn_right(p: &mut Painter, pal: &Palette, right: f32, cy: f32, icon: Option<&str>, label: &str, kind: Kind, st: St) -> Rect {
    let w = match icon {
        Some(_) => button::width_with_icon(p, label, kind),
        None => button::width(p, label, kind),
    };
    let r = Rect::new(right - w, cy - button::HEIGHT / 2.0, w, button::HEIGHT);
    button::draw_with_icon(p, pal, r, icon, label, kind, look(st));
    r
}
pub fn btn_left(p: &mut Painter, pal: &Palette, x: f32, cy: f32, icon: Option<&str>, label: &str, kind: Kind, st: St) -> Rect {
    let w = match icon {
        Some(_) => button::width_with_icon(p, label, kind),
        None => button::width(p, label, kind),
    };
    btn_right(p, pal, x + w, cy, icon, label, kind, st)
}

/// A key cap. Returns its width.
pub fn keycap(p: &mut Painter, pal: &Palette, x: f32, cy: f32, label: &str, ground: Rgb) -> f32 {
    let w = (p.measure(Face::Ui, T_META, label) + 14.0).max(24.0);
    let r = Rect::new(x, cy - 11.0, w, 22.0);
    let edge = mix(ground, pal.text, if pal.dark { 0.22 } else { 0.2 });
    p.rbox(Rect::new(r.x, r.y + 1.0, r.w, r.h), R_SMALL, edge);
    p.frame(r, R_SMALL, mix(ground, pal.text, if pal.dark { 0.07 } else { 0.0 }), edge);
    if !pal.dark {
        p.rbox(r.inset(1.0), R_SMALL - 1.0, WHITE);
    }
    p.text_center(Face::Ui, T_META, r, label, pal.text);
    w
}

/// Several key caps in a row. Returns the width used.
pub fn keys(p: &mut Painter, pal: &Palette, x: f32, cy: f32, labels: &[&str], ground: Rgb) -> f32 {
    let mut at = x;
    for (i, k) in labels.iter().enumerate() {
        if i > 0 {
            at += 4.0;
        }
        at += keycap(p, pal, at, cy, k, ground);
    }
    at - x
}

pub const I_STAR_FILL: &str = "M8 1.8l1.9 4 4.3 .5-3.2 3 .9 4.3L8 11.5l-3.9 2.1 .9-4.3-3.2-3 4.3-.5z";

/// A filled star, 16 px box centred on `(cx, cy)`, scaled by `size / 16`.
pub fn star(p: &mut Painter, cx: f32, cy: f32, c: Rgb) {
    let old = p.offset(cx - 8.0, cy - 8.0);
    p.fill_path(&Path::svg(I_STAR_FILL), c, 1.0);
    p.restore_offset(old);
}

/// A dark plate over a picture with white text: a recording's length, "HDR".
pub fn plate(p: &mut Painter, x: f32, bottom: f32, icon: Option<&str>, text: &str) -> f32 {
    let tw = p.measure(Face::Semibold, T_MICRO, text);
    let lead = if icon.is_some() { 13.0 } else { 0.0 };
    let w = tw + lead + 10.0;
    let r = Rect::new(x, bottom - 18.0, w, 18.0);
    p.rbox_a(r, R_SMALL, rgb(0x111214), 0.82);
    if let Some(i) = icon {
        p.icon(i, 9.0, r.x + 9.5, r.cy(), WHITE);
    }
    p.text(Face::Semibold, T_MICRO, r.x + 5.0 + lead, r.cy(), text, WHITE, tw + 2.0);
    w
}

/// Six dots: the grip of something that is dragged. 6 wide, 10 high, centred on `(cx, cy)`.
pub fn grip(p: &mut Painter, cx: f32, cy: f32, c: Rgb) {
    for i in 0..2 {
        for j in 0..3 {
            dot(p, cx - 2.0 + i as f32 * 4.0, cy - 4.0 + j as f32 * 4.0, 1.0, c);
        }
    }
}

/// The width of [`drag_chip`].
pub const DRAG_W: f32 = 54.0;

/// Drag out: a small copy of the capture itself with a grip before it, in a hairline frame.
/// It is the thing to take, not a picture of a file: press and drag starts the file drag.
/// `stack` draws a second sheet behind (several captures); `off` is a capture that cannot leave.
pub fn drag_chip(p: &mut Painter, cx: &Cx, right: f32, cy: f32, shot: usize, ground: Rgb, stack: bool, st: St) -> Rect {
    let pal = cx.pal;
    let r = Rect::new(right - DRAG_W, cy - button::HEIGHT / 2.0, DRAG_W, button::HEIGHT);
    let off = st == St::Off;
    let fill = match st {
        St::Hover | St::Open => mix(ground, pal.text, 0.07),
        _ => ground,
    };
    p.frame(r, R_CONTROL, fill, mix(ground, pal.text, if off { 0.10 } else if pal.dark { 0.22 } else { 0.20 }));
    grip(p, r.x + 9.0, cy, if off { pal.faint } else { pal.muted });
    let t = Rect::new(r.x + 17.0, cy - 10.0, 30.0, 20.0);
    let edge = mix(ground, pal.text, 0.34);
    if stack {
        p.rbox(Rect::new(t.x + 3.0, t.y - 2.5, t.w - 3.0, t.h), 2.0, edge);
        p.rbox(Rect::new(t.x + 3.0 + p.px(), t.y - 2.5 + p.px(), t.w - 3.0 - 2.0 * p.px(), t.h), 2.0, mix(ground, pal.text, 0.12));
    }
    let t = if stack { Rect::new(t.x, t.y + 1.0, t.w - 3.0, t.h - 1.0) } else { t };
    p.rbox(t.inset(-p.px()), 2.5, edge);
    cx.shots.cover(p, shot, t, 0.0);
    if off {
        p.fill_a(t.inset(-p.px()), ground, 0.62);
    }
    r
}
