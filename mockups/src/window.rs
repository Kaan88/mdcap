//! The main window: the editor with its strip, the grid of the library, the trim editor and the
//! settings page. 1280 by 800, with the toolkit's own title row.

use mdshared_ui::chrome::{WIN_BTN_W, WinButton, draw_win_button};
use mdshared_ui::dropdown::{self, DROPDOWN_H, Dropdown, draw_dropdown};
use mdshared_ui::gfx::{Face, Hatch, Painter, Rect, rgb};
use mdshared_ui::glyph;
use mdshared_ui::overlay::{dialog_button_w, draw_dialog_button};
use mdshared_ui::scroll::draw_scrollbar;
use mdshared_ui::segments::{self, SEGMENT_H, draw_selector};
use mdshared_ui::slider::draw_progress;
use mdshared_ui::textfield::{FieldColors, TextField};
use mdshared_ui::theme::Palette;
use mdshared_ui::toggle::{self, TOGGLE_H, TOGGLE_W, Toggle, draw_toggle};

use crate::kit::*;
use crate::bars;
use mdcap_draw::toolbar::{self, Row as BarRow, Strip};

pub const W: f32 = 1280.0;
pub const H: f32 = 800.0;
const TITLE: f32 = 40.0;
const TOOLROW: f32 = 44.0;
const STRIP: f32 = 156.0;
const STATUS: f32 = 28.0;

/// The page and the title row: the name, the gear and the caption buttons.
fn frame(p: &mut Painter, pal: &Palette, gear_on: bool) {
    p.fill(Rect::new(0.0, 0.0, W, H), pal.page);
    p.fill(Rect::new(0.0, 0.0, W, TITLE), pal.title);
    p.icon(I_CAMERA, 16.0, 22.0, TITLE / 2.0, pal.accent);
    p.text(Face::Semibold, 13.0, 40.0, TITLE / 2.0, "mdcap", pal.text, 80.0);
    let buttons = [WinButton::Min, WinButton::Max, WinButton::Close];
    for (i, b) in buttons.into_iter().enumerate() {
        let x = W - WIN_BTN_W * (3 - i) as f32;
        draw_win_button(p, pal, b, Rect::new(x, 0.0, WIN_BTN_W, TITLE), false, false, false);
    }
    let gear = Rect::new(W - 3.0 * WIN_BTN_W - 40.0, 4.0, 32.0, 32.0);
    icon_btn(p, pal, gear, glyph::GEAR, gear_on);
}

fn status(p: &mut Painter, pal: &Palette, left: &str, right: &str) {
    let r = Rect::new(0.0, H - STATUS, W, STATUS);
    p.fill(r, pal.bar);
    divider_h(p, pal, 0.0, r.y, W);
    p.text(Face::Ui, 12.0, 16.0, r.cy(), left, pal.muted, W / 2.0);
    p.text_right(Face::Ui, 12.0, W - 16.0, r.cy(), right, pal.muted);
}

/// A dark plate in a thumbnail's corner: a recording's length.
fn length_plate(p: &mut Painter, r: Rect, text: &str) {
    let w = p.measure(Face::Semibold, 11.0, text) + 26.0;
    let plate = Rect::new(r.right() - w - 5.0, r.bottom() - 23.0, w, 18.0);
    p.rbox_a(plate, 4.0, rgb(0x16181C), 0.88);
    p.icon(glyph::PLAY, 9.0, plate.x + 10.0, plate.cy(), WHITE);
    p.text(Face::Semibold, 11.0, plate.x + 18.0, plate.cy(), text, WHITE, 60.0);
}

/// What a capture in the strip or the grid is.
struct Entry {
    when: &'static str,
    what: &'static str,
    starred: bool,
    length: Option<&'static str>,
}

const fn shot(when: &'static str, what: &'static str) -> Entry {
    Entry { when, what, starred: false, length: None }
}

const ENTRIES: [Entry; 14] = [
    shot("14:02", "Edge - Pull requests"),
    Entry { when: "13:40", what: "mdedit - chrome.rs", starred: true, length: None },
    Entry { when: "11:15", what: "Purge", starred: false, length: Some("0:12") },
    shot("10:58", "Explorer"),
    shot("09:31", "mdview - CATALOGUE.md"),
    shot("18:44", "Edge - Actions"),
    Entry { when: "17:20", what: "mdmix", starred: false, length: Some("0:41") },
    shot("16:05", "Terminal"),
    Entry { when: "12:12", what: "mdplay", starred: true, length: None },
    shot("21:30", "Settings"),
    shot("19:02", "Edge - Releases"),
    Entry { when: "15:47", what: "Barbican", starred: false, length: Some("1:03") },
    shot("11:26", "mdedit - host.rs"),
    shot("09:10", "Explorer"),
];

/// A thumbnail with its marks; `selected` rings it.
fn entry_thumb(p: &mut Painter, pal: &Palette, r: Rect, i: usize, selected: bool) {
    if selected {
        p.rbox(r.inset(-3.0), 7.0, pal.accent);
        p.rbox(r.inset(-1.0), 5.0, pal.page);
    }
    thumb(p, pal, r, i);
    let e = &ENTRIES[i];
    if let Some(len) = e.length {
        length_plate(p, r, len);
    }
    if e.starred {
        star(p, r.right() - 21.0, r.y + 4.0, AMBER);
    }
}

/// The strip of recent captures down the left edge.
fn strip(p: &mut Painter, pal: &Palette, selected: usize) {
    let top = TITLE + TOOLROW;
    let r = Rect::new(0.0, top, STRIP, H - top - STATUS);
    p.fill(r, pal.bar);
    divider_v(p, pal, r.right(), r.y, r.h);
    for i in 0..6 {
        let t = Rect::new(16.0, r.y + 14.0 + i as f32 * 104.0, 124.0, 76.0);
        entry_thumb(p, pal, t, i, i == selected);
        let ink = if i == selected { pal.text } else { pal.muted };
        let when = if i < 5 { ENTRIES[i].when.to_string() } else { format!("Yesterday {}", ENTRIES[i].when) };
        p.text(Face::Ui, 11.5, t.x + 2.0, t.bottom() + 12.0, &when, ink, t.w);
    }
    let foot = Rect::new(0.0, r.bottom() - 40.0, STRIP, 40.0);
    p.fill(foot, pal.bar);
    divider_h(p, pal, 0.0, foot.y, STRIP);
    label_btn(p, pal, 12.0, foot.cy(), I_GRID, "All captures");
    draw_scrollbar(
        p,
        pal,
        Rect::new(STRIP - 10.0, r.y + 2.0, 8.0, r.h - 44.0),
        Rect::new(STRIP - 8.0, r.y + 6.0, 4.0, 180.0),
        false,
    );
}

/// The row under the title: the tools at the left, the file and the delivery buttons at the
/// right; under it the options row, for what is selected. Both are the application's own strips.
fn tool_rows(p: &mut Painter, pal: &Palette) {
    let r = Rect::new(0.0, TITLE, W, TOOLROW);
    p.fill(r, pal.bar);
    // The strip's corner of the row: what the strip shows.
    p.text(
        Face::Semibold,
        12.5,
        16.0,
        r.cy(),
        "Recent",
        pal.text,
        100.0,
    );
    let row = |left, right| BarRow { left, right };
    bars::draw(
        p,
        pal,
        Rect::new(STRIP, TITLE + 2.0, W - STRIP - 4.0, toolbar::ROW),
        row(
            bars::tools(true, "Select · V"),
            vec![bars::files(), bars::delivery()],
        ),
        Some("Rectangle · R"),
    );
    let options = Rect::new(STRIP, TITLE + TOOLROW, W - STRIP, toolbar::ROW);
    p.fill(options, pal.bar);
    divider_h(p, pal, STRIP, options.bottom(), W - STRIP);
    bars::draw(
        p,
        pal,
        Rect::new(STRIP, options.y, W - STRIP - 4.0, toolbar::ROW),
        row(bars::rectangle_options(), vec![bars::selection()]),
        None,
    );
}

pub fn editor(p: &mut Painter, pal: &Palette) {
    frame(p, pal, false);
    tool_rows(p, pal);
    strip(p, pal, 0);
    let top = TITLE + TOOLROW + toolbar::ROW + 1.0;
    let canvas = Rect::new(STRIP + 1.0, top, W - STRIP - 1.0, H - top - STATUS);
    p.fill(canvas, pal.pane);
    let (cw, ch) = (SEL.w, SEL.h);
    let cap = Rect::new(
        canvas.x + (canvas.w - cw) / 2.0,
        canvas.y + (canvas.h - ch) / 2.0,
        cw,
        ch,
    );
    p.shadow(cap, 0.0, pal.dark);
    capture_piece(p, pal, cap.x, cap.y, cw, ch, true);
    // The rectangle annotation is the selected object: handles at its corners.
    let obj = Rect::new(
        cap.x + NOTE_RECT.x,
        cap.y + NOTE_RECT.y,
        NOTE_RECT.w,
        NOTE_RECT.h,
    );
    for (x, y) in [
        (obj.x, obj.y),
        (obj.right(), obj.y),
        (obj.x, obj.bottom()),
        (obj.right(), obj.bottom()),
        (obj.cx(), obj.y),
        (obj.cx(), obj.bottom()),
    ] {
        p.frame(
            Rect::new(x - 4.0, y - 4.0, 8.0, 8.0),
            2.0,
            WHITE,
            pal.accent,
        );
    }
    status(p, pal, "812 × 460   PNG   Saved", "");
    bars::draw(
        p,
        pal,
        Rect::new(W - 200.0, H - STATUS, 196.0, STATUS),
        BarRow {
            left: Vec::new(),
            right: vec![bars::zoom()],
        },
        None,
    );
    // The pointer rests on the Rectangle tool: its tip shows, with its key.
    let tools = Strip::layout(
        Rect::new(STRIP, TITLE + 2.0, W - STRIP - 4.0, toolbar::ROW),
        BarRow {
            left: bars::tools(true, "Select · V"),
            right: vec![bars::files(), bars::delivery()],
        },
    );
    bars::tip(p, pal, &tools, "Rectangle · R", (W, H));
}

pub fn grid(p: &mut Painter, pal: &Palette) {
    frame(p, pal, false);
    let head = Rect::new(0.0, TITLE, W, 56.0);
    p.fill(head, pal.bar);
    divider_h(p, pal, 0.0, head.bottom(), W);
    // The search field, the toolkit's text field in a frame drawn here.
    let field = Rect::new(24.0, head.y + 12.0, 380.0, 32.0);
    p.frame(field, 5.0, pal.field, pal.popup_line);
    p.icon(glyph::SEARCH, 14.0, field.x + 15.0, field.cy(), pal.muted);
    let colors = FieldColors {
        text: pal.text,
        placeholder: pal.muted,
        selection: pal.selection,
        caret: pal.text,
    };
    let area = Rect::new(field.x + 28.0, field.y + 1.0, field.w - 34.0, field.h - 2.0);
    TextField::new().draw(
        p,
        area,
        Face::Ui,
        13.0,
        &colors,
        "Search by date, program or window title",
        false,
        false,
    );
    let labels = ["All", "Screenshots", "Recordings", "Starred"];
    let sw = segments::bar_width(p, &labels);
    let seg = Rect::new(field.right() + 16.0, head.cy() - SEGMENT_H / 2.0, sw, SEGMENT_H);
    draw_selector(p, pal, seg, &labels, Some(0), None);
    p.text_right(Face::Ui, 12.5, W - 24.0, head.cy(), "214 captures     6.2 GB of 20 GB", pal.muted);

    let groups: [(&str, std::ops::Range<usize>); 3] = [
        ("Today", 0..5),
        ("Yesterday", 5..9),
        ("2 December", 9..14),
    ];
    let mut y = head.bottom() + 18.0;
    for (name, range) in groups {
        p.text(Face::Semibold, 13.0, 24.0, y + 8.0, name, pal.text, 300.0);
        y += 26.0;
        for (k, i) in range.enumerate() {
            let t = Rect::new(24.0 + k as f32 * 246.0, y, 228.0, 140.0);
            entry_thumb(p, pal, t, i, i == 0);
            let e = &ENTRIES[i];
            let used = p.text(Face::Semibold, 12.0, t.x + 2.0, t.bottom() + 14.0, e.when, pal.text, 60.0);
            p.text(Face::Ui, 12.0, t.x + 2.0 + used + 8.0, t.bottom() + 14.0, e.what, pal.muted, t.w - used - 12.0);
        }
        y += 140.0 + 44.0;
    }
    draw_scrollbar(
        p,
        pal,
        Rect::new(W - 12.0, head.bottom() + 2.0, 10.0, H - head.bottom() - STATUS - 4.0),
        Rect::new(W - 9.0, head.bottom() + 6.0, 4.0, 260.0),
        false,
    );
    status(p, pal, "1 selected     Enter opens it     Drag it out to share", "Library: 90 days, 20 GB");
}

pub fn trim(p: &mut Painter, pal: &Palette) {
    frame(p, pal, false);
    // The row under the title names the recording; frames can leave as screenshots.
    let row = Rect::new(0.0, TITLE, W, TOOLROW);
    p.fill(row, pal.bar);
    divider_h(p, pal, 0.0, row.bottom(), W);
    p.text(Face::Semibold, 12.5, 16.0, row.cy(), "Recent", pal.text, 100.0);
    p.icon(I_VIDEO, 16.0, STRIP + 26.0, row.cy(), pal.muted);
    let used = p.text(Face::Semibold, 13.0, STRIP + 44.0, row.cy(), "Recording, today 11:15", pal.text, 300.0);
    p.text(
        Face::Ui,
        12.5,
        STRIP + 44.0 + used + 14.0,
        row.cy(),
        "Purge     1280 x 720     AV1, 60 fps     12.0 s     12 MB",
        pal.muted,
        500.0,
    );
    let fw = 28.0 + p.measure(Face::Ui, 13.0, "Frame as screenshot") + 10.0;
    label_btn(p, pal, W - 12.0 - fw, row.cy(), I_CAMERA, "Frame as screenshot");
    strip(p, pal, 2);

    let top = TITLE + TOOLROW + 1.0;
    let canvas = Rect::new(STRIP + 1.0, top, W - STRIP - 1.0, H - top - STATUS);
    p.fill(canvas, pal.pane);
    let video = Rect::new(canvas.x + (canvas.w - 720.0) / 2.0, canvas.y + 18.0, 720.0, 405.0);
    p.shadow(video, 0.0, pal.dark);
    capture_piece(p, pal, video.x, video.y, video.w, video.h, false);

    // Play, step and the time.
    let ty = video.bottom() + 28.0;
    let cx = canvas.cx();
    icon_btn(p, pal, Rect::new(cx - 52.0, ty - 16.0, 32.0, 32.0), glyph::BACK, false);
    p.rbox(Rect::new(cx - 16.0, ty - 16.0, 32.0, 32.0), 16.0, pal.accent);
    p.icon(glyph::PLAY, 13.0, cx + 1.0, ty, pal.on_accent);
    icon_btn(p, pal, Rect::new(cx + 20.0, ty - 16.0, 32.0, 32.0), glyph::FORWARD, false);
    p.text(Face::Mono, 13.0, cx + 70.0, ty, "00:03.96 / 00:12.00", pal.text, 220.0);
    p.text_right(Face::Ui, 12.0, cx - 70.0, ty, "I and O mark     X cuts     arrows step a frame", pal.muted);

    // The timeline: a ruler, a strip of frames, what is cut away dimmed and hatched.
    let line = Rect::new(canvas.x + 24.0, ty + 44.0, canvas.w - 48.0, 60.0);
    for s in 0..=6 {
        let x = line.x + line.w * s as f32 / 6.0;
        p.fill(Rect::new(x.min(line.right() - 1.0), line.y - 8.0, 1.0, 6.0), pal.faint);
        let label = format!("0:{:02}", s * 2);
        if s < 6 {
            p.text(Face::Ui, 11.0, x + 4.0, line.y - 12.0, &label, pal.muted, 40.0);
        }
    }
    let old = p.clip(line);
    let n = 12;
    let fw = line.w / n as f32;
    for i in 0..n {
        thumb(p, pal, Rect::new(line.x + i as f32 * fw, line.y, fw - 1.0, line.h), 2 + (i / 5) * 5);
    }
    p.restore(old);
    let at = |t: f32| line.x + line.w * t;
    for (from, to) in [(0.0, 0.08), (0.40, 0.52), (0.86, 1.0)] {
        let cut = Rect::new(at(from), line.y, at(to) - at(from), line.h);
        p.fill_a(cut, pal.pane, 0.78);
        p.hatch(cut, 0.0, Hatch::new(pal.muted));
    }
    for (from, to) in [(0.08, 0.40), (0.52, 0.86)] {
        let kept = Rect::new(at(from), line.y, at(to) - at(from), line.h);
        outline(p, kept, 2.0, pal.accent);
    }
    for t in [0.08_f32, 0.86] {
        let hnd = Rect::new(at(t) - 5.0, line.y - 4.0, 10.0, line.h + 8.0);
        p.rbox(hnd, 3.0, pal.accent);
        p.rbox(Rect::new(hnd.cx() - 1.0, hnd.cy() - 8.0, 2.0, 16.0), 1.0, pal.on_accent);
    }
    let head = at(0.33);
    p.fill(Rect::new(head - 1.0, line.y - 16.0, 2.0, line.h + 22.0), pal.text);
    p.polygon(&[(head - 6.0, line.y - 18.0), (head + 6.0, line.y - 18.0), (head, line.y - 9.0)], pal.text);

    // Export.
    let ex = Rect::new(line.x, line.bottom() + 26.0, line.w, 56.0);
    p.frame(ex, 8.0, if pal.dark { pal.bar } else { pal.field }, pal.line);
    p.text(Face::Semibold, 13.0, ex.x + 16.0, ex.cy(), "Kept 7.92 s of 12.00 s", pal.text, 200.0);
    p.text(Face::Ui, 12.5, ex.x + 180.0, ex.cy(), "1 cut", pal.muted, 80.0);
    let bw = dialog_button_w(p, "Export").max(88.0);
    let b = Rect::new(ex.right() - 12.0 - bw, ex.cy() - 16.0, bw, 32.0);
    draw_dialog_button(p, pal, b, "Export", true, false, false);
    p.text_right(Face::Ui, 12.5, b.x - 16.0, ex.cy(), "about 3.1 MB", pal.muted);
    let how = Rect::new(b.x - 120.0 - 190.0, ex.cy() - DROPDOWN_H / 2.0, 190.0, DROPDOWN_H);
    let d = Dropdown::new([(0usize, "Exact (encode again)"), (1, "Fast (cut at key frames)")], 0);
    draw_dropdown(p, pal, how, &d, dropdown::Look::default());
    let labels = ["MP4", "Animated WebP"];
    let sw = segments::bar_width(p, &labels);
    let seg = Rect::new(how.x - 14.0 - sw, ex.cy() - SEGMENT_H / 2.0, sw, SEGMENT_H);
    draw_selector(p, pal, seg, &labels, Some(0), None);

    status(p, pal, "The recording itself is kept; an export is a new file", "Today 11:15     Purge");
}

// ----------------------------------------------------------------------------------------------
// Settings.

/// What stands at the right of a settings row.
enum Ctl {
    Keys(&'static [&'static str]),
    Drop(&'static str, f32),
    Switch(bool),
    Button(&'static str),
    Usage(f32, &'static str),
}

struct Row {
    label: &'static str,
    note: &'static str,
    ctl: Ctl,
}

const ROW_H: f32 = 52.0;
const CARD_HEAD: f32 = 42.0;

fn card_height(rows: &[Row], foot: Option<&str>) -> f32 {
    CARD_HEAD + rows.len() as f32 * ROW_H + if foot.is_some() { 38.0 } else { 4.0 }
}

fn card(p: &mut Painter, pal: &Palette, x: f32, y: f32, w: f32, title: &str, rows: &[Row], foot: Option<&str>) -> f32 {
    let h = card_height(rows, foot);
    let r = Rect::new(x, y, w, h);
    p.frame(r, 8.0, if pal.dark { pal.bar } else { pal.field }, pal.line);
    p.text(Face::Semibold, 14.0, x + 16.0, y + CARD_HEAD / 2.0 + 2.0, title, pal.text, w - 32.0);
    for (i, row) in rows.iter().enumerate() {
        let ry = y + CARD_HEAD + i as f32 * ROW_H;
        divider_h(p, pal, x + 16.0, ry, w - 32.0);
        let cy = ry + ROW_H / 2.0;
        if row.note.is_empty() {
            p.text(Face::Ui, 13.0, x + 16.0, cy, row.label, pal.text, w * 0.55);
        } else {
            p.text(Face::Ui, 13.0, x + 16.0, cy - 9.0, row.label, pal.text, w * 0.55);
            p.text(Face::Ui, 11.5, x + 16.0, cy + 9.0, row.note, pal.muted, w * 0.6);
        }
        let right = x + w - 16.0;
        match row.ctl {
            Ctl::Keys(keys) => {
                let mut total = 0.0;
                for k in keys {
                    total += p.measure(Face::Ui, 12.0, k) + 16.0 + 6.0;
                }
                let mut kx = right - total + 6.0;
                for k in keys {
                    kx += keycap(p, pal, kx, cy, k) + 6.0;
                }
            }
            Ctl::Drop(value, dw) => {
                let d = Dropdown::new([(0usize, value)], 0);
                let dr = Rect::new(right - dw, cy - DROPDOWN_H / 2.0, dw, DROPDOWN_H);
                draw_dropdown(p, pal, dr, &d, dropdown::Look::default());
            }
            Ctl::Switch(on) => {
                let tr = Rect::new(right - TOGGLE_W, cy - TOGGLE_H / 2.0, TOGGLE_W, TOGGLE_H);
                draw_toggle(p, pal, tr, &Toggle::new(on), toggle::Look::default());
            }
            Ctl::Button(label) => {
                let bw = dialog_button_w(p, label);
                let br = Rect::new(right - bw, cy - 15.0, bw, 30.0);
                draw_dialog_button(p, pal, br, label, false, false, false);
            }
            Ctl::Usage(share, label) => {
                let bw = dialog_button_w(p, label);
                let br = Rect::new(right - bw, cy - 15.0, bw, 30.0);
                draw_dialog_button(p, pal, br, label, false, false, false);
                let bar = Rect::new(br.x - 16.0 - 150.0, cy - 2.0, 150.0, 4.0);
                draw_progress(p, pal, bar, share);
            }
        }
    }
    if let Some(text) = foot {
        let fy = y + CARD_HEAD + rows.len() as f32 * ROW_H;
        divider_h(p, pal, x + 16.0, fy, w - 32.0);
        p.icon(glyph::INFO, 13.0, x + 23.0, fy + 19.0, pal.muted);
        p.text(Face::Ui, 12.0, x + 38.0, fy + 19.0, text, pal.muted, w - 54.0);
    }
    y + h
}

/// The key table: one row a key, with its mode and what happens after the capture.
fn keys_card(p: &mut Painter, pal: &Palette, x: f32, y: f32, w: f32) -> f32 {
    const KEY_ROW: f32 = 46.0;
    let rows: [(&[&str], &str, Option<&str>); 4] = [
        (&["PrtSc"], "Select", Some("As the setting says")),
        (&["Win", "Shift", "S"], "Select", Some("As the setting says")),
        (&["Win", "Shift", "R"], "Record", None),
        (&["Ctrl", "Shift", "PrtSc"], "Last region", Some("Quiet")),
    ];
    let h = CARD_HEAD + rows.len() as f32 * KEY_ROW + KEY_ROW + 38.0;
    p.frame(Rect::new(x, y, w, h), 8.0, if pal.dark { pal.bar } else { pal.field }, pal.line);
    let right = x + w - 16.0;
    let (mode_w, after_w) = (150.0, 180.0);
    let after_x = right - after_w;
    let mode_x = after_x - 10.0 - mode_w;
    let hy = y + CARD_HEAD / 2.0 + 2.0;
    p.text(Face::Semibold, 14.0, x + 16.0, hy, "Keys", pal.text, 200.0);
    p.text(Face::Ui, 11.5, mode_x + 2.0, hy + 2.0, "Mode", pal.muted, mode_w);
    p.text(Face::Ui, 11.5, after_x + 2.0, hy + 2.0, "After the capture", pal.muted, after_w);
    for (i, (keys, mode, after)) in rows.iter().enumerate() {
        let ry = y + CARD_HEAD + i as f32 * KEY_ROW;
        divider_h(p, pal, x + 16.0, ry, w - 32.0);
        let cy = ry + KEY_ROW / 2.0;
        let mut kx = x + 16.0;
        for k in keys.iter() {
            kx += keycap(p, pal, kx, cy, k) + 6.0;
        }
        let d = Dropdown::new([(0usize, *mode)], 0);
        draw_dropdown(p, pal, Rect::new(mode_x, cy - DROPDOWN_H / 2.0, mode_w, DROPDOWN_H), &d, dropdown::Look::default());
        match after {
            Some(a) => {
                let d = Dropdown::new([(0usize, *a)], 0);
                draw_dropdown(p, pal, Rect::new(after_x, cy - DROPDOWN_H / 2.0, after_w, DROPDOWN_H), &d, dropdown::Look::default());
            }
            None => {
                p.text(Face::Ui, 12.0, after_x + 2.0, cy, "Opens the trim editor", pal.muted, after_w);
            }
        }
    }
    let ay = y + CARD_HEAD + rows.len() as f32 * KEY_ROW;
    divider_h(p, pal, x + 16.0, ay, w - 32.0);
    let bw = dialog_button_w(p, "Add a key");
    draw_dialog_button(p, pal, Rect::new(x + 16.0, ay + KEY_ROW / 2.0 - 15.0, bw, 30.0), "Add a key", false, false, false);
    p.text_right(Face::Ui, 11.5, right, ay + KEY_ROW / 2.0, "Click a key to change it; right-click a row to remove it", pal.muted);
    let fy = ay + KEY_ROW;
    divider_h(p, pal, x + 16.0, fy, w - 32.0);
    p.icon(glyph::INFO, 13.0, x + 23.0, fy + 19.0, pal.muted);
    p.text(
        Face::Ui,
        12.0,
        x + 38.0,
        fy + 19.0,
        "Windows' own use of these keys is switched off while mdcap runs, and restored when it is removed.",
        pal.muted,
        w - 54.0,
    );
    y + h
}

pub fn settings(p: &mut Painter, pal: &Palette) {
    frame(p, pal, true);
    let head = Rect::new(0.0, TITLE, W, 56.0);
    icon_btn(p, pal, Rect::new(20.0, head.cy() - 16.0, 32.0, 32.0), glyph::BACK, false);
    p.text(Face::Semibold, 20.0, 62.0, head.cy(), "Settings", pal.text, 300.0);
    let labels = ["General", "Appearance", "About"];
    let sw = segments::bar_width(p, &labels);
    let seg = Rect::new(W - 32.0 - sw, head.cy() - SEGMENT_H / 2.0, sw, SEGMENT_H);
    draw_selector(p, pal, seg, &labels, Some(0), None);

    let (lx, rx, cw) = (32.0, 652.0, 596.0);
    let top = head.bottom() + 8.0;

    let y = keys_card(p, pal, lx, top, cw);
    let shots = [
        Row { label: "After a screenshot", note: "", ctl: Ctl::Drop("Annotate in place", 210.0) },
        Row { label: "Format", note: "", ctl: Ctl::Drop("PNG", 210.0) },
        Row { label: "Also write a copy to a folder", note: "A flat picture of each finished capture", ctl: Ctl::Switch(true) },
        Row { label: "Folder", note: "%USERPROFILE%\\Pictures\\Screenshots", ctl: Ctl::Button("Change...") },
        Row { label: "Pointer", note: "Captured as a layer of its own", ctl: Ctl::Drop("Hidden", 210.0) },
    ];
    card(p, pal, lx, y + 16.0, cw, "Screenshots", &shots, None);

    let rec = [
        Row { label: "Codec", note: "Encoded by the graphics card", ctl: Ctl::Drop("AV1", 210.0) },
        Row { label: "Frames a second", note: "", ctl: Ctl::Drop("60", 210.0) },
        Row { label: "Sound", note: "", ctl: Ctl::Drop("The whole system", 210.0) },
        Row { label: "Keep HDR", note: "Records HDR10 on an HDR display", ctl: Ctl::Switch(false) },
        Row { label: "Count down from three", note: "", ctl: Ctl::Switch(true) },
    ];
    let y = card(p, pal, rx, top, cw, "Recording", &rec, None);
    let lib = [
        Row { label: "Keep captures for", note: "Starred captures are never cleaned", ctl: Ctl::Drop("90 days", 210.0) },
        Row { label: "Use at most", note: "", ctl: Ctl::Drop("20 GB", 210.0) },
        Row { label: "In use", note: "6.2 GB in 214 captures", ctl: Ctl::Usage(0.31, "Clean now") },
    ];
    card(p, pal, rx, y + 16.0, cw, "Library", &lib, None);
}
