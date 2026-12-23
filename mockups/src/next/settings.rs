//! Settings: a page of the same window. The left list holds the pages; the card holds one page,
//! drawn by the toolkit's inline form. The key table is the one piece the form has no row for.

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::dropdown::{self, DROPDOWN_H, Dropdown, draw_dropdown};
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::settings::{Form, Row, Style};

use super::ds::*;
use super::shell::{self, I_APPS, I_CAMERA, I_TEXT_SCAN, I_VIDEO, Title, row};

pub const PAGE_W: f32 = 680.0;

/// The settings list at the left: Back, then the pages.
fn side(p: &mut Painter, cx: &Cx, selected: usize) {
    let pal = cx.pal;
    let back = Rect::new(S2, shell::LIST_TOP, SIDE_W - 2.0 * S2, 30.0);
    p.icon(glyph::BACK, 16.0, back.x + 20.0, back.cy(), pal.muted);
    p.text(Face::Semibold, T_STRONG, back.x + 38.0, back.cy(), "Settings", pal.text, 120.0);
    let pages = [
        row(glyph::KEYBOARD, "Keys", ""),
        row(I_CAMERA, "Screenshots", ""),
        row(I_VIDEO, "Recording", ""),
        row(I_APPS, "Library", ""),
        row(I_TEXT_SCAN, "Text recognition", ""),
        row(glyph::SUN, "Appearance", ""),
        row(glyph::DOWNLOAD, "Updates", ""),
        row(glyph::INFO, "About", ""),
    ];
    shell::rows(p, cx, back.bottom() + S2 + 2.0, &pages, Some(selected), None);
    p.text(Face::Ui, T_MICRO, S2 + 12.0, cx.h - 20.0, "mdcap 0.5.0", pal.muted, 150.0);
}

/// The window with a settings page's title; returns the rectangle for the page's content. The
/// title stands where the Library's does (HEAD_CY in a header HEAD_H high) and nothing is
/// written under it: a page's groups say what it is.
fn page(p: &mut Painter, cx: &Cx, selected: usize, name: &str) -> Rect {
    let pal = cx.pal;
    shell::title(p, cx, Title { gear_on: true, ..Default::default() });
    let wide = cx.w >= 820.0;
    if wide {
        side(p, cx, selected);
    }
    let card = shell::card(p, cx, if wide { SIDE_W } else { 0.0 });
    let pad = if card.w < 600.0 { S4 } else { S6 };
    let w = (card.w - 2.0 * pad).min(PAGE_W);
    let x = card.x + pad;
    let mut tx = x;
    if !wide {
        icon_btn(p, pal, Rect::new(card.x + S2, card.y + HEAD_CY - 16.0, 32.0, 32.0), glyph::BACK, St::Rest);
        tx = card.x + S2 + 32.0 + S2;
    }
    p.text(Face::Semibold, T_TITLE, tx, card.y + HEAD_CY, name, pal.text, w);
    Rect::new(x, card.y + HEAD_H, w, card.h - HEAD_H)
}

/// The form's look: the chosen segment is a neutral raised pill on a quiet track, so a page of
/// choices has no accent but its switches.
fn style(cx: &Cx) -> Style {
    let pal = cx.pal;
    let ground = if pal.dark { pal.bar } else { pal.field };
    let mut s = Style::CLASSIC;
    s.radius = R_CARD;
    s.neutral_segments = true;
    s.segment_track = Some((mix(ground, pal.text, if pal.dark { 0.07 } else { 0.06 }), mix(ground, pal.text, if pal.dark { 0.13 } else { 0.11 })));
    s
}

fn form(p: &mut Painter, cx: &Cx, area: Rect, rows: Vec<Row>, segments: &[u32], dropdowns: &[u32]) {
    form_with(p, cx, area, rows, segments, dropdowns, None);
}

/// The same with one row that cannot be used now, and why.
fn form_with(p: &mut Painter, cx: &Cx, area: Rect, rows: Vec<Row>, segments: &[u32], dropdowns: &[u32], off: Option<(u32, &str)>) {
    let mut f = Form::new("", rows).inline(area.w).style(style(cx));
    for id in segments {
        f.show_as_segments(*id);
    }
    for id in dropdowns {
        f.show_as_dropdown(*id);
    }
    if let Some((id, why)) = off {
        f.set_disabled(id, Some(why.into()));
    }
    f.layout(p, area);
    f.draw(p, cx.pal, area, false);
}

/// Keys: the table of capture keys, then what holds for all of them.
pub fn keys_page(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let area = page(p, cx, 0, "Keys");
    let table: [(&[&str], &str, &str); 5] = [
        (&["PrtSc"], "Region or window", "Annotate in place"),
        (&["Win", "Shift", "S"], "Region or window", "Annotate in place"),
        (&["Win", "Shift", "R"], "Record a region", "Open in mdcap"),
        (&["Ctrl", "Shift", "PrtSc"], "Last region again", "Copy and save, no toolbar"),
        (&["Alt", "PrtSc"], "Window under the pointer", "Open in mdcap"),
    ];
    const ROW: f32 = 44.0;
    const HEAD: f32 = 34.0;
    let narrow = area.w < 640.0;
    let card_fill = if pal.dark { pal.bar } else { pal.field };
    let h = HEAD + table.len() as f32 * ROW + ROW;
    let r = Rect::new(area.x, area.y, area.w, h);
    p.frame(r, R_CARD, card_fill, pal.line);
    let right = r.right() - 14.0;
    let more_x = right - 28.0;
    let then_w = if narrow { 0.0 } else { 204.0 };
    let then_x = more_x - S2 - then_w;
    let kind_w = if narrow { (area.w - 14.0 - 150.0 - 60.0).min(220.0) } else { 196.0 };
    let kind_x = then_x - if narrow { 0.0 } else { S2 } - kind_w;
    let hy = r.y + HEAD / 2.0 + 1.0;
    p.text(Face::Ui, T_META, r.x + 14.0, hy, "Key", pal.muted, 100.0);
    p.text(Face::Ui, T_META, kind_x + 2.0, hy, "Captures", pal.muted, kind_w);
    if !narrow {
        p.text(Face::Ui, T_META, then_x + 2.0, hy, "Then", pal.muted, then_w);
    }
    for (i, (keycaps, kind, then)) in table.iter().enumerate() {
        let y = r.y + HEAD + i as f32 * ROW;
        hline(p, pal.line, r.x + 1.0, y, r.w - 2.0);
        let cy = y + ROW / 2.0;
        keys(p, pal, r.x + 14.0, cy, keycaps, card_fill);
        let d = Dropdown::new([(0usize, *kind)], 0);
        draw_dropdown(p, pal, Rect::new(kind_x, cy - DROPDOWN_H / 2.0, kind_w, DROPDOWN_H), &d, dropdown::Look::default());
        if !narrow {
            let d = Dropdown::new([(0usize, *then)], 0);
            draw_dropdown(p, pal, Rect::new(then_x, cy - DROPDOWN_H / 2.0, then_w, DROPDOWN_H), &d, dropdown::Look::default());
        }
        p.icon(glyph::MORE, 16.0, more_x + 14.0, cy, pal.muted);
    }
    let y = r.y + HEAD + table.len() as f32 * ROW;
    hline(p, pal.line, r.x + 1.0, y, r.w - 2.0);
    btn_left(p, pal, r.x + 8.0, y + ROW / 2.0, Some(glyph::PLUS), "Add a key", Kind::Subtle, St::Rest);
    let _ = button::HEIGHT;

    let rest = Rect::new(area.x, r.bottom() + S4, area.w, area.bottom() - r.bottom() - S4);
    let old = p.clip(Rect::new(rest.x - 4.0, rest.y, rest.w + 8.0, rest.h));
    form(
        p,
        cx,
        rest,
        vec![
            Row::header("All keys"),
            Row::toggle(1, "Take these keys from Windows", true).help("Also turns off Win+S and Win+R. Applies after you sign in again."),
            Row::choice(2, "Delay for a timed capture", &["3 s", "5 s", "10 s"], 0),
            Row::action(3, "Size presets", "Edit…"),
            Row::toggle(4, "Pause all keys", false).help("Also in the tray menu."),
        ],
        &[2],
        &[],
    );
    p.restore(old);
}

/// Recording: where the codec, the frame rate and HDR sit.
pub fn recording_page(p: &mut Painter, cx: &Cx) {
    let area = page(p, cx, 2, "Recording");
    form(
        p,
        cx,
        area,
        vec![
            Row::header("Picture"),
            Row::choice(1, "Codec", &["H.264", "HEVC", "AV1"], 2).help("Encoded by the graphics card. H.264 plays everywhere."),
            Row::choice(2, "Frames a second", &["30", "60", "120", "Display"], 1),
            Row::toggle(3, "Record HDR as HDR10", true).help("On an HDR display. Off records a correct SDR picture."),
            Row::toggle(4, "Show the pointer", true),
            Row::header("Sound"),
            Row::choice(5, "Record", &["System sound", "One program", "Nothing"], 0),
            Row::header("Start"),
            Row::toggle(6, "Count down from 3", true),
            Row::choice(7, "After stopping", &["Open in mdcap", "Save quietly"], 0),
        ],
        &[1, 2],
        &[5, 7],
    );
}

/// Library: cleaning by age and size, and the folder copy.
pub fn library_page(p: &mut Painter, cx: &Cx) {
    let area = page(p, cx, 3, "Library");
    form_with(
        p,
        cx,
        area,
        vec![
            Row::header("Cleaning"),
            Row::choice(1, "Remove captures older than", &["Never", "30 days", "90 days", "1 year"], 0).help("Starred captures are never removed."),
            Row::choice(2, "Keep the library under", &["No limit", "10 GB", "20 GB", "50 GB"], 0).help("The oldest go first."),
            Row::action(3, "6.2 GB in 214 captures", "Clean now"),
            Row::header("Folder copy"),
            Row::toggle(4, "Also save each capture to a folder", true).help("A flat picture, with its annotations burned in."),
            Row::action(5, "C:\\Users\\mira\\Pictures\\Screenshots", "Change…"),
            Row::choice(6, "Format", &["PNG", "JPEG", "WebP", "AVIF", "JPEG XL"], 0),
        ],
        &[],
        &[1, 2, 6],
        Some((3, "Choose an age or a size first.")),
    );
}
