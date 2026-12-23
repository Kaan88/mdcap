//! Small parts every view shares, drawn with the toolkit from [`Look`]: hairlines, the quiet
//! icon button, floating panels, key caps, the marks over a picture and the drag-out chip.

use super::look::*;
use mdshared_text::image::Image;
use mdshared_ui::{
    controls::{
        button::{self, IconTint, Kind},
        icon_button,
    },
    focus,
    gfx::{Face, Painter, Path, Rect, Rgb, Shade, mix},
    glyph,
};

/// Icons the window needs beside the toolkit's and the tools', on the same 16 px grid.
pub(super) mod icons {
    pub const CAMERA: &str = "M2.5 5h2.2l1-1.5h4.6l1 1.5h2.2a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5h-11a.5 .5 0 0 1-.5-.5v-7a.5 .5 0 0 1 .5-.5zM5.7 8.8a2.3 2.3 0 1 0 4.6 0a2.3 2.3 0 1 0-4.6 0z";
    pub const VIDEO: &str = "M2.5 4.5h7a.5 .5 0 0 1 .5 .5v6a.5 .5 0 0 1-.5 .5h-7a.5 .5 0 0 1-.5-.5V5a.5 .5 0 0 1 .5-.5zM10 7l4-2v6l-4-2z";
    pub const STAR: &str = "M8 2l1.8 3.8 4.2 .5-3.1 2.9 .8 4.1L8 11.3l-3.7 2 .8-4.1L2 6.3l4.2-.5z";
    /// A code of bars.
    pub const BARCODE: &str = "M2.5 3.5v9M4.8 3.5v9M7 3.5v9M10 3.5v9M12 3.5v9M13.8 3.5v9";
    /// The library.
    pub const APPS: &str =
        "M2.5 2.5h4.5v4.5H2.5zM9 2.5h4.5v4.5H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z";
    /// Annotated.
    pub const PEN_MARK: &str =
        "M3 13l.6-2.8 7-7a1.2 1.2 0 0 1 1.7 0l.5 .5a1.2 1.2 0 0 1 0 1.7l-7 7z";
}

/// A line of one device pixel.
pub(super) fn hline(p: &mut Painter, c: Rgb, x: f32, y: f32, w: f32) {
    let px = p.px();
    p.fill(Rect::new(x, y, w, px), c);
}

pub(super) fn vline(p: &mut Painter, c: Rgb, x: f32, y: f32, h: f32) {
    let px = p.px();
    p.fill(Rect::new(x, y, px, h), c);
}

pub(super) fn dot(p: &mut Painter, cx: f32, cy: f32, radius: f32, c: Rgb) {
    p.rbox(
        Rect::new(cx - radius, cy - radius, radius * 2., radius * 2.),
        radius,
        c,
    );
}

/// A floating panel (the dock, a flyout): the popup colours, an edge and a soft shadow, which
/// high contrast leaves out.
pub(super) fn floating(p: &mut Painter, look: &Look, r: Rect, radius: f32) {
    let pal = &look.pal;
    if !look.high_contrast {
        let shades = [Shade::new(0., 6., 18., 0.42), Shade::new(0., 1., 3., 0.30)];
        p.soft_shadow(r, radius, &shades, if pal.dark { 0.9 } else { 0.42 });
    }
    p.frame(r, radius, pal.popup, pal.popup_line);
}

/// The shadow and the hairline of a capture lying on the stage. Draw the capture over it.
pub(super) fn lift(p: &mut Painter, look: &Look, r: Rect) {
    if !look.high_contrast {
        let shades = [Shade::new(0., 8., 28., 0.38), Shade::new(0., 1., 2., 0.30)];
        p.soft_shadow(r, 0., &shades, if look.pal.dark { 1. } else { 0.5 });
    }
    p.fill(r.inset(-p.px()), look.hairline());
}

/// The hairline that keeps a thumbnail's own edge visible on any ground, drawn over it.
pub(super) fn thumb_edge(p: &mut Painter, look: &Look, r: Rect) {
    let px = p.px();
    let (c, a) = if look.pal.dark {
        (WHITE, 0.10)
    } else {
        (BLACK, 0.12)
    };
    p.fill_a(Rect::new(r.x, r.y, r.w, px), c, a);
    p.fill_a(Rect::new(r.x, r.bottom() - px, r.w, px), c, a);
    p.fill_a(Rect::new(r.x, r.y + px, px, r.h - 2. * px), c, a);
    p.fill_a(Rect::new(r.right() - px, r.y + px, px, r.h - 2. * px), c, a);
}

/// The toolkit's subtle icon button. A disabled one is a faint glyph without the toolkit's
/// frame, which in a row of frameless buttons reads as a field.
pub(super) fn icon_btn(p: &mut Painter, look: &Look, r: Rect, icon: &str, state: button::Look) {
    if state.disabled {
        p.icon(icon, icon_button::ICON, r.cx(), r.cy(), look.pal.faint);
    } else {
        icon_button::draw_tinted(p, &look.pal, r, icon, state, IconTint::Ink);
    }
}

/// An icon button that is on: the accent's tint of `ground` under an accent icon.
pub(super) fn icon_on(p: &mut Painter, look: &Look, r: Rect, icon: &str, ground: Rgb) {
    p.rbox(r, R_CONTROL, look.tint(ground));
    p.icon(icon, icon_button::ICON, r.cx(), r.cy(), look.pal.accent);
}

/// The width of the toolkit's button with or without a leading icon.
pub(super) fn button_w(p: &mut Painter, icon: Option<&str>, label: &str, kind: Kind) -> f32 {
    match icon {
        Some(_) => button::width_with_icon(p, label, kind),
        None => button::width(p, label, kind),
    }
}

fn keycap_w(p: &mut Painter, label: &str) -> f32 {
    (p.measure(Face::Ui, T_META, label) + 14.).max(24.)
}

/// How wide [`keycaps`] are.
pub(super) fn keycaps_w(p: &mut Painter, labels: &[&str]) -> f32 {
    let caps: f32 = labels.iter().map(|label| keycap_w(p, label)).sum();
    caps + S1 * labels.len().saturating_sub(1) as f32
}

/// A key cap. Returns its width.
pub(super) fn keycap(
    p: &mut Painter,
    look: &Look,
    x: f32,
    cy: f32,
    label: &str,
    ground: Rgb,
) -> f32 {
    let pal = &look.pal;
    let w = keycap_w(p, label);
    let r = Rect::new(x, cy - 11., w, 22.);
    let edge = if look.high_contrast {
        pal.line
    } else {
        mix(ground, pal.text, if pal.dark { 0.22 } else { 0.2 })
    };
    p.rbox(Rect::new(r.x, r.y + 1., r.w, r.h), R_SMALL, edge);
    let face = match (look.high_contrast, pal.dark) {
        (true, _) => ground,
        (_, true) => mix(ground, pal.text, 0.07),
        _ => WHITE,
    };
    p.frame(r, R_SMALL, face, edge);
    p.text_center(Face::Ui, T_META, r, label, pal.text);
    w
}

/// Several key caps in a row, 4 between. Returns the width used.
pub(super) fn keycaps(
    p: &mut Painter,
    look: &Look,
    x: f32,
    cy: f32,
    labels: &[&str],
    ground: Rgb,
) -> f32 {
    let mut at = x;
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            at += S1;
        }
        at += keycap(p, look, at, cy, label, ground);
    }
    at - x
}

/// A filled star, 16 px, centred on `(cx, cy)`: the one filled icon, for a star that is on.
pub(super) fn star(p: &mut Painter, cx: f32, cy: f32) {
    let old = p.offset(cx - 8., cy - 8.);
    p.fill_path(
        &Path::svg("M8 1.8l1.9 4 4.3 .5-3.2 3 .9 4.3L8 11.5l-3.9 2.1 .9-4.3-3.2-3 4.3-.5z"),
        AMBER,
        1.,
    );
    p.restore_offset(old);
}

/// The star over a picture: 12 px on a dark disc of 18, centred on `(cx, cy)`.
pub(super) fn star_mark(p: &mut Painter, cx: f32, cy: f32) {
    p.rbox_a(Rect::new(cx - 9., cy - 9., 18., 18.), 9., PLATE, 0.72);
    let old = p.offset(cx - 6., cy - 6.2);
    p.fill_path(
        &Path::svg(
            "M6 1.2l1.45 3.05 3.3 .4-2.45 2.3 .65 3.3L6 8.65 3.05 10.25l.65-3.3-2.45-2.3 3.3-.4z",
        ),
        AMBER,
        1.,
    );
    p.restore_offset(old);
}

/// A dark plate over a picture with white text ("HDR", a recording's length), its bottom left
/// corner at `(x, bottom)`. Returns its width.
pub(super) fn plate(p: &mut Painter, x: f32, bottom: f32, icon: Option<&str>, text: &str) -> f32 {
    let tw = p.measure(Face::Semibold, T_MICRO, text);
    let lead = if icon.is_some() { 13. } else { 0. };
    let r = Rect::new(x, bottom - 18., tw + lead + 10., 18.);
    p.rbox_a(r, R_SMALL, PLATE, PLATE_ALPHA);
    if let Some(icon) = icon {
        p.icon(icon, 9., r.x + 9.5, r.cy(), WHITE);
    }
    let x = r.x + 5. + lead;
    p.text(Face::Semibold, T_MICRO, x, r.cy(), text, WHITE, tw + 2.);
    r.w
}

/// A recording's length as its plate says it: `0:41`, `1:02:03`.
pub(super) fn length(ms: u64) -> String {
    let s = ms / 1000;
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

/// The plate of a recording's length with its play glyph.
pub(super) fn length_plate(p: &mut Painter, x: f32, bottom: f32, ms: u64) -> f32 {
    plate(p, x, bottom, Some(glyph::PLAY), &length(ms))
}

/// Draws `image` cut to fill `r`: a tall picture keeps its top, a wide one its middle.
pub(super) fn cover(p: &mut Painter, image: &Image, r: Rect) {
    if image.width == 0 || image.height == 0 || r.w <= 0. || r.h <= 0. {
        return;
    }
    let (w, h) = (image.width as f32, image.height as f32);
    let scale = (r.w / w).max(r.h / h);
    let placed = Rect::new(r.cx() - w * scale / 2., r.y, w * scale, h * scale);
    let clip = p.clip(r);
    p.image(&image.rgba, image.width, image.height, placed, 0., 1.);
    p.restore(clip);
}

/// `text` cut at its start to fit `room`, for a path, whose end says most.
pub(super) fn end_of(p: &mut Painter, size: f32, text: &str, room: f32) -> String {
    if p.measure(Face::Ui, size, text) <= room {
        return text.into();
    }
    let starts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let cut = |i: usize| format!("\u{2026}{}", &text[starts[i]..]);
    // The longest end that fits.
    let from = starts.partition_point(|&at| {
        let end = format!("\u{2026}{}", &text[at..]);
        p.measure(Face::Ui, size, &end) > room
    });
    if from < starts.len() {
        cut(from)
    } else {
        String::new()
    }
}

/// The width of [`drag_chip`].
pub(super) const DRAG_W: f32 = 54.;

/// Drag out: a small copy of the capture with a grip before it, in a hairline frame `r`
/// ([`DRAG_W`] by the toolkit's button height). `stack` draws a second sheet behind (several
/// captures); a disabled one is a capture that cannot leave.
pub(super) fn drag_chip(
    p: &mut Painter,
    look: &Look,
    r: Rect,
    image: Option<&Image>,
    ground: Rgb,
    stack: bool,
    state: button::Look,
) {
    let pal = &look.pal;
    let off = state.disabled;
    let fill = if !off && (state.hovered || state.pressed) {
        look.hover(ground)
    } else {
        ground
    };
    let line = match (look.high_contrast, off, pal.dark) {
        (true, ..) => pal.line,
        (_, true, _) => mix(ground, pal.text, 0.10),
        (_, _, true) => mix(ground, pal.text, 0.22),
        _ => mix(ground, pal.text, 0.20),
    };
    p.frame(r, R_CONTROL, fill, line);
    for (i, j) in [(0., 0.), (1., 0.), (0., 1.), (1., 1.), (0., 2.), (1., 2.)] {
        let (x, y) = (r.x + 7. + i * 4., r.cy() - 4. + j * 4.);
        dot(p, x, y, 1., if off { pal.faint } else { pal.muted });
    }
    let mut sheet = Rect::new(r.x + 17., r.cy() - 10., 30., 20.);
    let edge = mix(ground, pal.text, 0.34);
    let px = p.px();
    if stack {
        let back = Rect::new(sheet.x + 3., sheet.y - 2.5, sheet.w - 3., sheet.h);
        p.rbox(back, 2., edge);
        p.rbox(back.inset(px), 2., mix(ground, pal.text, 0.12));
        sheet = Rect::new(sheet.x, sheet.y + 1., sheet.w - 3., sheet.h - 1.);
    }
    p.rbox(sheet.inset(-px), 2.5, edge);
    match image {
        Some(image) => cover(p, image, sheet),
        None => p.fill(sheet, pal.field),
    }
    if off {
        p.fill_a(sheet.inset(-px), ground, 0.62);
    }
    if state.focused {
        focus::draw_ring(p, pal, r, R_CONTROL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_is_minutes_and_seconds_until_it_needs_hours() {
        assert_eq!(length(0), "0:00");
        assert_eq!(length(41_900), "0:41");
        assert_eq!(length(3_599_999), "59:59");
        assert_eq!(length(3_723_000), "1:02:03");
    }
}
