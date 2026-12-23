//! The measures, colours and small drawn parts of the library page, as docs/ui-design.md
//! ("Foundations") gives them.

use std::collections::HashMap;

use mdshared_ui::controls::{button, icon_button};
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, mix, rgb};
use mdshared_ui::theme::Palette;

pub const WHITE: Rgb = [255, 255, 255];
pub const BLACK: Rgb = [0, 0, 0];
/// A star that is on.
pub const AMBER: Rgb = rgb(0xF2A31B);
/// Marks that lie over a picture.
pub const OVER: Rgb = rgb(0x111214);

/// Plates, headings of the list.
pub const T_MICRO: f32 = 11.0;
/// Second lines and counts.
pub const T_META: f32 = 12.0;
pub const T_BODY: f32 = 13.0;
pub const T_STRONG: f32 = 14.0;
pub const T_TITLE: f32 = 20.0;

pub const R_SMALL: f32 = 4.0;
pub const R_CARD: f32 = 8.0;

pub const I_CAMERA: &str = "M2.5 5h2.2l1-1.5h4.6l1 1.5h2.2a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5h-11a.5 .5 0 0 1-.5-.5v-7a.5 .5 0 0 1 .5-.5zM5.7 8.8a2.3 2.3 0 1 0 4.6 0a2.3 2.3 0 1 0-4.6 0z";
pub const I_VIDEO: &str = "M2.5 4.5h7a.5 .5 0 0 1 .5 .5v6a.5 .5 0 0 1-.5 .5h-7a.5 .5 0 0 1-.5-.5V5a.5 .5 0 0 1 .5-.5zM10 7l4-2v6l-4-2z";
pub const I_STAR: &str = "M8 2l1.8 3.8 4.2 .5-3.1 2.9 .8 4.1L8 11.3l-3.7 2 .8-4.1L2 6.3l4.2-.5z";
pub const I_APPS: &str = "M2.5 2.5h4.5v4.5H2.5zM9 2.5h4.5v4.5H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z";
pub const I_PEN_MARK: &str = "M3 13l.6-2.8 7-7a1.2 1.2 0 0 1 1.7 0l.5 .5a1.2 1.2 0 0 1 0 1.7l-7 7z";
const STAR_16: &str = "M8 1.8l1.9 4 4.3 .5-3.2 3 .9 4.3L8 11.5l-3.9 2.1 .9-4.3-3.2-3 4.3-.5z";
const STAR_12: &str =
    "M6 1.2l1.45 3.05 3.3 .4-2.45 2.3 .65 3.3L6 8.65 3.05 10.25l.65-3.3-2.45-2.3 3.3-.4z";

/// The tint of what is chosen, on `ground`.
pub fn tint(pal: &Palette, ground: Rgb) -> Rgb {
    mix(ground, pal.accent, if pal.dark { 0.24 } else { 0.14 })
}

/// The hover fill on the chrome and on the card.
pub fn hover(pal: &Palette, ground: Rgb) -> Rgb {
    mix(ground, pal.text, 0.05)
}

/// A flat block where something is still to come.
pub fn blank(pal: &Palette) -> Rgb {
    mix(pal.page, pal.text, if pal.dark { 0.07 } else { 0.06 })
}

pub fn dot(p: &mut Painter, cx: f32, cy: f32, radius: f32, c: Rgb) {
    p.rbox(
        Rect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0),
        radius,
        c,
    );
}

/// The filled star of a button, 16 px.
pub fn star(p: &mut Painter, cx: f32, cy: f32) {
    let old = p.offset(cx - 8.0, cy - 8.0);
    p.fill_path(&Path::svg(STAR_16), AMBER, 1.0);
    p.restore_offset(old);
}

/// A star on its dark disc at a picture's top right.
pub fn star_mark(p: &mut Painter, r: Rect) {
    let (cx, cy) = (r.right() - 13.0, r.y + 13.0);
    p.rbox_a(Rect::new(cx - 9.0, cy - 9.0, 18.0, 18.0), 9.0, OVER, 0.72);
    let old = p.offset(cx - 6.0, cy - 6.2);
    p.fill_path(&Path::svg(STAR_12), AMBER, 1.0);
    p.restore_offset(old);
}

/// A dark plate with white text over a picture's foot. Returns its width.
pub fn plate(p: &mut Painter, x: f32, bottom: f32, icon: Option<&str>, text: &str) -> f32 {
    let tw = p.measure(Face::Semibold, T_MICRO, text);
    let lead = if icon.is_some() { 13.0 } else { 0.0 };
    let r = Rect::new(x, bottom - 18.0, tw + lead + 10.0, 18.0);
    p.rbox_a(r, R_SMALL, OVER, 0.82);
    if let Some(icon) = icon {
        p.icon(icon, 9.0, r.x + 9.5, r.cy(), WHITE);
    }
    p.text(
        Face::Semibold,
        T_MICRO,
        r.x + 5.0 + lead,
        r.cy(),
        text,
        WHITE,
        tw + 2.0,
    );
    r.w
}

/// A ring round a rounded rectangle, `width` wide, its middle on the edge of `r`.
pub fn ring(p: &mut Painter, r: Rect, radius: f32, width: f32, c: Rgb) {
    // One dash longer than any tile's outline: a solid line.
    p.frame_dashed(r, radius, width, 1.0e5, 0.0, c);
}

pub fn icon_btn(p: &mut Painter, pal: &Palette, r: Rect, icon: &str, look: button::Look) {
    icon_button::draw_tinted(p, pal, r, icon, look, button::IconTint::Ink);
}

/// How wide the caps of one key combination are.
pub fn keys_w(p: &mut Painter, caps: &[String]) -> f32 {
    let widths: f32 = caps.iter().map(|k| keycap_w(p, k)).sum();
    widths + 4.0 * caps.len().saturating_sub(1) as f32
}

fn keycap_w(p: &mut Painter, label: &str) -> f32 {
    (p.measure(Face::Ui, T_META, label) + 14.0).max(24.0)
}

/// The caps of one key combination in a row.
pub fn keys(p: &mut Painter, pal: &Palette, mut x: f32, cy: f32, caps: &[String]) {
    let ground = pal.page;
    let edge = mix(ground, pal.text, if pal.dark { 0.22 } else { 0.2 });
    for label in caps {
        let r = Rect::new(x, cy - 11.0, keycap_w(p, label), 22.0);
        p.rbox(Rect::new(r.x, r.y + 1.0, r.w, r.h), R_SMALL, edge);
        let fill = if pal.dark {
            mix(ground, pal.text, 0.07)
        } else {
            WHITE
        };
        p.frame(r, R_SMALL, fill, edge);
        p.text_center(Face::Ui, T_META, r, label, pal.text);
        x += r.w + 4.0;
    }
}

/// The width of [`drag_chip`].
pub const DRAG_W: f32 = 54.0;

/// Drag out: a small copy of the capture with a grip before it. `stack` draws a second sheet
/// behind it, for several. `picture` draws the capture into the rectangle it is given.
pub fn drag_chip(
    p: &mut Painter,
    pal: &Palette,
    r: Rect,
    hovered: bool,
    stack: bool,
    picture: impl FnOnce(&mut Painter, Rect),
) {
    let ground = pal.page;
    let fill = if hovered {
        mix(ground, pal.text, 0.07)
    } else {
        ground
    };
    let frame = mix(ground, pal.text, if pal.dark { 0.22 } else { 0.20 });
    p.frame(r, button::RADIUS, fill, frame);
    let cy = r.cy();
    for i in 0..6 {
        let (column, row) = ((i % 2) as f32, (i / 2) as f32);
        dot(
            p,
            r.x + 7.0 + column * 4.0,
            cy - 4.0 + row * 4.0,
            1.0,
            pal.muted,
        );
    }
    let px = p.px();
    let mut t = Rect::new(r.x + 17.0, cy - 10.0, 30.0, 20.0);
    let edge = mix(ground, pal.text, 0.34);
    if stack {
        let back = Rect::new(t.x + 3.0, t.y - 2.5, t.w - 3.0, t.h);
        p.rbox(back, 2.0, edge);
        p.rbox(back.inset(px), 2.0, mix(ground, pal.text, 0.12));
        t = Rect::new(t.x, t.y + 1.0, t.w - 3.0, t.h - 1.0);
    }
    p.rbox(t.inset(-px), 2.5, edge);
    picture(p, t);
}

/// Twelve hues a person tells apart at 12 px, all of about the same weight.
const PROGRAMS: [u32; 12] = [
    0x4B57C9, 0x3D8BEB, 0x5B6270, 0x1F7A4D, 0xA2468C, 0xD9822B, 0xC4453F, 0x7A54C7, 0x2F9E8F,
    0x8A6A3B, 0xE07A9B, 0x7C9A2E,
];

/// A colour for each program, from its name, so that it keeps it from day to day. Two that
/// would share one get different ones while there are colours left.
pub fn program_colours<'a>(names: impl IntoIterator<Item = &'a str>) -> HashMap<String, Rgb> {
    let mut names: Vec<&str> = names.into_iter().collect();
    // In the order of the names and not of the counts, which change with every capture.
    names.sort_unstable();
    let mut taken = [false; PROGRAMS.len()];
    let mut out = HashMap::with_capacity(names.len());
    for name in names {
        let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x100_0000_01b3)
        });
        let first = ((hash >> 32) % PROGRAMS.len() as u64) as usize;
        let free = (0..PROGRAMS.len())
            .map(|k| (first + k) % PROGRAMS.len())
            .find(|&at| !taken[at])
            .unwrap_or(first);
        taken[free] = true;
        out.insert(name.to_owned(), rgb(PROGRAMS[free]));
    }
    out
}

/// "6.2 GB", as Windows counts.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_have_colours_of_their_own_while_there_are_enough() {
        let names: Vec<String> = (0..12).map(|n| format!("Program {n}")).collect();
        let colours = program_colours(names.iter().map(String::as_str));
        let mut seen: Vec<_> = colours.values().collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 12);
        // The order they come in does not matter, and there may be more than colours.
        let back = program_colours(names.iter().rev().map(String::as_str));
        assert_eq!(colours, back);
        let many: Vec<String> = (0..40).map(|n| format!("P{n}")).collect();
        assert_eq!(program_colours(many.iter().map(String::as_str)).len(), 40);
    }

    #[test]
    fn sizes_read_as_windows_writes_them() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1_023, "1.0 KB"),
            (6_657_199_309, "6.2 GB"),
            (880_803_840, "840 MB"),
        ] {
            assert_eq!(size_text(bytes), text);
        }
    }
}
