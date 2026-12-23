//! The parts of the window every screen has: the title row with the search field, the left
//! column (the strip of the editor, the list of the library and of settings) and the content
//! card.

use mdshared_ui::chrome::{WIN_BTN_W, WinButton, draw_win_button};
use mdshared_ui::controls::field::{FrameState, FrameStyle, draw_frame};
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, mix};
use mdshared_ui::glyph;
use mdshared_ui::slider::draw_progress;

use super::content::ENTRIES;
use super::ds::*;

pub const I_CAMERA: &str = "M2.5 5h2.2l1-1.5h4.6l1 1.5h2.2a.5 .5 0 0 1 .5 .5v7a.5 .5 0 0 1-.5 .5h-11a.5 .5 0 0 1-.5-.5v-7a.5 .5 0 0 1 .5-.5zM5.7 8.8a2.3 2.3 0 1 0 4.6 0a2.3 2.3 0 1 0-4.6 0z";
pub const I_VIDEO: &str = "M2.5 4.5h7a.5 .5 0 0 1 .5 .5v6a.5 .5 0 0 1-.5 .5h-7a.5 .5 0 0 1-.5-.5V5a.5 .5 0 0 1 .5-.5zM10 7l4-2v6l-4-2z";
pub const I_STAR: &str = "M8 2l1.8 3.8 4.2 .5-3.1 2.9 .8 4.1L8 11.3l-3.7 2 .8-4.1L2 6.3l4.2-.5z";
pub const I_APPS: &str = "M2.5 2.5h4.5v4.5H2.5zM9 2.5h4.5v4.5H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z";
/// Drag out, in the overlay's dock: the same six dots as the main window's drag chip.
pub const I_GRIP: &str = "M5.6 4h.8M9.6 4h.8M5.6 8h.8M9.6 8h.8M5.6 12h.8M9.6 12h.8";
pub const I_TEXT_SCAN: &str = "M2.5 5V3a.5 .5 0 0 1 .5-.5h2M11 2.5h2a.5 .5 0 0 1 .5 .5v2M13.5 11v2a.5 .5 0 0 1-.5 .5h-2M5 13.5H3a.5 .5 0 0 1-.5-.5v-2M5.5 6h5M8 6v4.5";
pub const I_PEN_MARK: &str = "M3 13l.6-2.8 7-7a1.2 1.2 0 0 1 1.7 0l.5 .5a1.2 1.2 0 0 1 0 1.7l-7 7z";

/// What the title row shows.
#[derive(Default)]
pub struct Title<'a> {
    pub query: Option<&'a str>,
    pub search_focus: bool,
    pub gear_on: bool,
    pub capture_open: bool,
}

/// The rectangles of the title row's parts, for a menu to hang from.
pub struct TitleRects {
    pub capture: Rect,
    pub search: Rect,
}

/// The application's mark: its logo, 20 px.
pub fn app_mark(p: &mut Painter, _pal: &mdshared_ui::theme::Palette, cx: f32, cy: f32) {
    logo(p, cx, cy, 20.0);
}

/// The window's ground and the title row. The row is 40 high: the mark and the name, the search
/// field in the middle, Capture, the gear and the caption buttons.
pub fn title(p: &mut Painter, cx: &Cx, t: Title) -> TitleRects {
    let pal = cx.pal;
    let (w, h) = (cx.w, cx.h);
    p.fill(Rect::new(0.0, 0.0, w, h), chrome(pal));
    let cy = TITLE_H / 2.0;
    let narrow = w < 720.0;
    app_mark(p, pal, 21.0, cy);
    if !narrow {
        p.text(Face::Semibold, T_BODY, 38.0, cy, "mdcap", pal.text, 60.0);
    }
    let buttons = [WinButton::Min, WinButton::Max, WinButton::Close];
    for (i, b) in buttons.into_iter().enumerate() {
        let x = w - WIN_BTN_W * (3 - i) as f32;
        draw_win_button(p, pal, b, Rect::new(x, 0.0, WIN_BTN_W, TITLE_H), false, false, false);
    }
    let mut right = w - 3.0 * WIN_BTN_W - 4.0;
    let gear = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
    if t.gear_on {
        icon_on(p, pal, gear, glyph::GEAR, chrome(pal));
    } else {
        icon_btn(p, pal, gear, glyph::GEAR, St::Rest);
    }
    right = gear.x - 4.0;
    // Capture: a subtle button with the camera, the word and a chevron (the word goes first).
    let label_w = if narrow { 0.0 } else { p.measure(Face::Ui, T_BODY, "Capture") + 6.0 };
    let cw = 10.0 + 16.0 + label_w + 6.0 + 12.0 + 8.0;
    let capture = Rect::new(right - cw, cy - 16.0, cw, 32.0);
    if t.capture_open {
        p.rbox(capture, R_CONTROL, pal.press);
    }
    p.icon(I_CAMERA, 16.0, capture.x + 18.0, cy, pal.text);
    if !narrow {
        p.text(Face::Ui, T_BODY, capture.x + 32.0, cy, "Capture", pal.text, 80.0);
    }
    p.icon(glyph::DOWN, 12.0, capture.right() - 14.0, cy, pal.muted);
    right = capture.x - 12.0;

    // The search field: 440 wide at most, centred on the window where there is room.
    let left = if narrow { 44.0 } else { 104.0 };
    let sw = (right - left).min(440.0);
    let sx = ((w - sw) / 2.0).clamp(left, (right - sw).max(left));
    let search = Rect::new(sx, cy - 14.0, sw, 28.0);
    draw_frame(
        p,
        pal,
        search,
        FrameStyle::Toolkit,
        FrameState { focused: t.search_focus, ..Default::default() },
    );
    p.icon(glyph::SEARCH, 14.0, search.x + 15.0, cy, pal.muted);
    match t.query {
        Some(q) => {
            let tw = p.text(Face::Ui, T_BODY, search.x + 30.0, cy, q, pal.text, search.w - 70.0);
            if t.search_focus {
                p.fill(Rect::new(search.x + 30.0 + tw + 1.0, cy - 8.0, 1.0, 16.0), pal.text);
            }
            p.icon(glyph::CLOSE, 12.0, search.right() - 16.0, cy, pal.muted);
        }
        None => {
            p.text(Face::Ui, T_BODY, search.x + 30.0, cy, "Search captures", pal.muted, search.w - 100.0);
            if search.w > 220.0 {
                let kw = p.measure(Face::Ui, T_MICRO, "Ctrl+F") + 10.0;
                let k = Rect::new(search.right() - kw - 5.0, cy - 9.0, kw, 18.0);
                p.frame(k, R_SMALL, mix(pal.field, pal.text, 0.05), mix(pal.field, pal.text, 0.18));
                p.text_center(Face::Ui, T_MICRO, k, "Ctrl+F", pal.muted);
            }
        }
    }
    TitleRects { capture, search }
}

/// The content card: from `left` to the window's right and bottom edges, its top left corner
/// rounded. Returns its rectangle.
pub fn card(p: &mut Painter, cx: &Cx, left: f32) -> Rect {
    let pal = cx.pal;
    let r = Rect::new(left, TITLE_H, cx.w - left, cx.h - TITLE_H);
    let old = p.clip(r);
    p.frame(Rect::new(r.x, r.y, r.w + 16.0, r.h + 16.0), if left > 0.0 { R_CARD } else { 0.0 }, card_fill(pal), pal.line);
    p.restore(old);
    r
}

fn card_fill(pal: &mdshared_ui::theme::Palette) -> Rgb {
    super::ds::card(pal)
}

/// A thumbnail's marks: a recording's length at the bottom left, the star at the top right.
pub fn marks(p: &mut Painter, r: Rect, i: usize, small: bool) {
    let e = &ENTRIES[i];
    let mut x = r.x + 4.0;
    if let Some(len) = e.length {
        x += plate(p, x, r.bottom() - 4.0, Some(glyph::PLAY), len) + 4.0;
    }
    if e.hdr && !small {
        plate(p, x, r.bottom() - 4.0, None, "HDR");
    }
    if e.star {
        dot_plate(p, r.right() - 13.0, r.y + 13.0);
        star_small(p, r.right() - 13.0, r.y + 13.0);
    }
}

fn dot_plate(p: &mut Painter, cx: f32, cy: f32) {
    p.rbox_a(Rect::new(cx - 9.0, cy - 9.0, 18.0, 18.0), 9.0, mdshared_ui::gfx::rgb(0x111214), 0.72);
}

fn star_small(p: &mut Painter, cx: f32, cy: f32) {
    let old = p.offset(cx - 6.0, cy - 6.2);
    p.fill_path(&Path::svg("M6 1.2l1.45 3.05 3.3 .4-2.45 2.3 .65 3.3L6 8.65 3.05 10.25l.65-3.3-2.45-2.3 3.3-.4z"), AMBER, 1.0);
    p.restore_offset(old);
}

/// The strip: the Library row on the command bar's centre line, then the newest captures, 104
/// wide, each as tall as its shape asks between 44 and 104, with the day as a small label where
/// it changes. The first day's label sits in the 24 between the bar's line and the stage's
/// padding line, so the first thumbnail starts where a fitted picture does.
pub fn strip(p: &mut Painter, cx: &Cx, selected: usize, hover: Option<usize>) {
    let pal = cx.pal;
    let x = S3;
    let tw = STRIP_W - 2.0 * S3;
    // Library: the way to the grid. Its centre is the command bar's (TITLE_H + BAR_H / 2).
    let lib = Rect::new(S2, TITLE_H + BAR_H / 2.0 - 16.0, STRIP_W - 2.0 * S2 + S1, 32.0);
    p.icon(I_APPS, 16.0, x + 8.0, lib.cy(), pal.muted);
    p.text(Face::Ui, T_BODY, x + 24.0, lib.cy(), "Library", pal.text, 70.0);
    p.text_right(Face::Ui, T_META, STRIP_W - S3, lib.cy(), "214", pal.muted);
    let mut y = TITLE_H + BAR_H + 1.0;
    let old = p.clip(Rect::new(0.0, y, STRIP_W, cx.h - y));
    let mut day = usize::MAX;
    for (i, e) in ENTRIES.iter().enumerate() {
        if y > cx.h {
            break;
        }
        if e.day != day {
            day = e.day;
            p.text(Face::Ui, T_MICRO, x, y + S3, super::content::DAYS[day].0, pal.muted, tw);
            y += S6;
        }
        let th = (tw / e.aspect()).clamp(44.0, 104.0).round();
        let r = Rect::new(x, y, tw, th);
        if i == selected {
            p.rbox(r.inset(-4.0), R_SMALL + 4.0, pal.accent);
            p.rbox(r.inset(-2.0), R_SMALL + 2.0, chrome(pal));
        } else if hover == Some(i) {
            p.rbox(r.inset(-4.0), R_SMALL + 4.0, pal.hover);
        }
        cx.shots.cover(p, i, r, R_SMALL);
        thumb_edge(p, pal, r);
        marks(p, r, i, true);
        y += th + S3;
    }
    p.restore(old);
}

/// The hairline that keeps a thumbnail's own edge visible on any ground.
pub fn thumb_edge(p: &mut Painter, pal: &mdshared_ui::theme::Palette, r: Rect) {
    let px = p.px();
    let c = if pal.dark { WHITE } else { BLACK };
    let a = if pal.dark { 0.10 } else { 0.12 };
    p.fill_a(Rect::new(r.x, r.y, r.w, px), c, a);
    p.fill_a(Rect::new(r.x, r.bottom() - px, r.w, px), c, a);
    p.fill_a(Rect::new(r.x, r.y + px, px, r.h - 2.0 * px), c, a);
    p.fill_a(Rect::new(r.right() - px, r.y + px, px, r.h - 2.0 * px), c, a);
}

/// Where the left list's first row starts: its centre is the card header's title's.
pub const LIST_TOP: f32 = TITLE_H + HEAD_CY - 15.0;

/// A row of the left list.
pub struct Row<'a> {
    pub icon: &'a str,
    pub label: &'a str,
    pub count: &'a str,
}

pub const fn row<'a>(icon: &'a str, label: &'a str, count: &'a str) -> Row<'a> {
    Row { icon, label, count }
}

/// Draws rows of the left list from `y`, 32 high, the one at `selected` chosen. Returns the y
/// after the last.
pub fn rows(p: &mut Painter, cx: &Cx, y: f32, rows: &[Row], selected: Option<usize>, hover: Option<usize>) -> f32 {
    let pal = cx.pal;
    for (i, r) in rows.iter().enumerate() {
        let rr = Rect::new(S2, y + i as f32 * 32.0, SIDE_W - 2.0 * S2, 30.0);
        let on = selected == Some(i);
        if on {
            p.rbox(rr, R_CONTROL, mix(chrome(pal), pal.text, if pal.dark { 0.09 } else { 0.07 }));
            p.rbox(Rect::new(rr.x, rr.y + 7.0, 3.0, rr.h - 14.0), 1.5, pal.accent);
        } else if hover == Some(i) {
            p.rbox(rr, R_CONTROL, mix(chrome(pal), pal.text, 0.05));
        }
        if !r.icon.is_empty() {
            p.icon(r.icon, 16.0, rr.x + 20.0, rr.cy(), if on { pal.text } else { pal.muted });
        }
        let face = if on { Face::Semibold } else { Face::Ui };
        p.text(face, T_BODY, rr.x + 38.0, rr.cy(), r.label, pal.text, rr.w - 38.0 - 44.0);
        p.text_right(Face::Ui, T_META, rr.right() - 10.0, rr.cy(), r.count, pal.muted);
    }
    y + rows.len() as f32 * 32.0
}

/// A small heading in the left list.
pub fn heading(p: &mut Painter, cx: &Cx, y: f32, text: &str) -> f32 {
    p.text(Face::Semibold, T_MICRO, S2 + 12.0, y + 18.0, text, cx.pal.muted, SIDE_W - 40.0);
    y + 32.0
}

/// A program's mark in the list: a small rounded square in a colour of its own.
pub fn app_dot(p: &mut Painter, cx_: f32, cy: f32, c: Rgb) {
    p.rbox(Rect::new(cx_ - 6.0, cy - 6.0, 12.0, 12.0), 3.5, c);
}

/// The library's list: kinds, programs, and how full the library is.
pub fn library_side(p: &mut Painter, cx: &Cx, selected: usize) {
    let kinds = [
        row(I_APPS, "All captures", "214"),
        row(I_CAMERA, "Screenshots", "186"),
        row(I_VIDEO, "Recordings", "28"),
        row(I_STAR, "Starred", "12"),
        row(I_PEN_MARK, "Annotated", "47"),
    ];
    let sel = (selected < 5).then_some(selected);
    let mut y = rows(p, cx, LIST_TOP, &kinds, sel, None);
    y = heading(p, cx, y + S1, "Programs");
    let apps = [
        row("", "Fennel", "74"),
        row("", "Codewright", "41"),
        row("", "Terminal", "23"),
        row("", "Tally", "17"),
        row("", "Parley", "12"),
        row("", "Waymark", "9"),
    ];
    let tints: [u32; 6] = [0x4B57C9, 0x3D8BEB, 0x5B6270, 0x1F7A4D, 0xA2468C, 0xD9822B];
    let top = y;
    let fits = (((cx.h - 84.0 - top) / 32.0).floor() as usize).min(apps.len());
    rows(p, cx, y, &apps[..fits], selected.checked_sub(5), None);
    for (i, t) in tints.iter().take(fits).enumerate() {
        app_dot(p, S2 + 20.0, top + i as f32 * 32.0 + 15.0, mdshared_ui::gfx::rgb(*t));
    }
    storage(p, cx, "6.2 GB", None);
}

/// How big the library is, at the foot of the list. Cleaning is off until the user chooses a limit
/// in Settings, and then this is one line; with a limit, `cleaning` has the share of it that is used
/// and what is cleaned.
pub fn storage(p: &mut Painter, cx: &Cx, used: &str, cleaning: Option<(f32, &str)>) {
    let pal = cx.pal;
    let fy = cx.h - if cleaning.is_some() { 64.0 } else { 44.0 };
    hline(p, pal.line, S4, fy, SIDE_W - 2.0 * S4);
    p.text(Face::Ui, T_META, S4 + 4.0, fy + 22.0, "Library", pal.text, 80.0);
    p.text_right(Face::Ui, T_META, SIDE_W - S4 - 4.0, fy + 22.0, used, pal.muted);
    if let Some((share, rule)) = cleaning {
        draw_progress(p, pal, Rect::new(S4 + 4.0, fy + 36.0, SIDE_W - 2.0 * S4 - 8.0, 4.0), share);
        p.text(Face::Ui, T_MICRO, S4 + 4.0, fy + 52.0, rule, pal.muted, SIDE_W - 2.0 * S4);
    }
}
