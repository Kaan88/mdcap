//! The library: the grid of every capture, grouped by day, with the list of kinds and programs
//! at its left; search results; and the header that turns into the selection's bar.

use mdshared_ui::check::{Tick, draw_tick};
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::menu_button;
use mdshared_ui::gfx::{Along, Face, Painter, Path, Rect, Rgb, mix, rgb};
use mdshared_ui::glyph;
use mdshared_ui::scroll::draw_scrollbar;
use mdshared_ui::theme::Palette;

use super::content::{DAYS, ENTRIES};
use super::ds::*;
use super::shell::{self, Title};

/// Below this width the list at the left goes and the header gets a filter button.
pub const SIDE_FROM: f32 = 820.0;
/// The tiles' height before a row is fitted, and the room under a tile for its two lines.
pub const TILE_H: f32 = 132.0;
pub const CAPTION_H: f32 = 40.0;
pub const TILE_GAP: f32 = 12.0;
pub const GROUP_H: f32 = 36.0;

pub struct Tile {
    pub i: usize,
    pub r: Rect,
}

/// How far a row's tiles may be widened or narrowed to fill the width: 6 %. The cut is the
/// picture's (cover), never a stretch.
pub const FILL: f32 = 0.06;

/// Rows of one height: every tile is `h` high and as wide as its shape asks (held between 4:5
/// and 11:5). Tiles go in a row until the next does not fit; a row that then lies within
/// [`FILL`] of the width is filled by widening or narrowing its tiles alike, any other row and
/// a day's last row stay left-aligned at their natural widths. No row changes height, so a
/// short day and a full one share one rhythm.
pub fn justify(items: &[usize], x: f32, mut y: f32, width: f32, h: f32) -> (Vec<Tile>, f32) {
    let natural = |i: usize| (ENTRIES[i].aspect().clamp(0.8, 2.2) * h).round();
    let mut out = Vec::new();
    let mut k = 0;
    while k < items.len() {
        // The tiles that fit, and the row's width with one more.
        let (mut n, mut sum) = (0, 0.0);
        while k + n < items.len() {
            let with = sum + natural(items[k + n]) + n as f32 * TILE_GAP;
            if n > 0 && with > width {
                break;
            }
            sum += natural(items[k + n]);
            n += 1;
        }
        let gaps = |n: usize| (n.max(1) - 1) as f32 * TILE_GAP;
        // One more tile, narrowed, when that is the smaller change and within the limit.
        if k + n < items.len() {
            let more = sum + natural(items[k + n]);
            let over = (more + gaps(n + 1)) / width - 1.0;
            let under = 1.0 - (sum + gaps(n)) / width;
            if over <= FILL && over < under {
                sum = more;
                n += 1;
            }
        }
        let last = k + n == items.len();
        let used = sum + gaps(n);
        let scale = if (used / width - 1.0).abs() <= FILL && !(last && used < width) {
            (width - gaps(n)) / sum
        } else {
            1.0
        };
        let mut tx = x;
        for j in 0..n {
            let i = items[k + j];
            let w = if scale != 1.0 && j + 1 == n { (x + width - tx).round() } else { (natural(i) * scale).round() };
            out.push(Tile { i, r: Rect::new(tx.round(), y.round(), w, h) });
            tx += w + TILE_GAP;
        }
        y += h + CAPTION_H + S2;
        k += n;
    }
    (out, y)
}

/// Rounds the corners of a picture already drawn square, by painting the ground back over
/// them. (The application rounds the thumbnail itself with `Painter::image`'s radius.)
fn round_corners(p: &mut Painter, r: Rect, rad: f32, ground: Rgb) {
    let k = rad * 0.4477;
    for (cx_, cy_, sx, sy) in [(r.x, r.y, 1.0, 1.0), (r.right(), r.y, -1.0, 1.0), (r.x, r.bottom(), 1.0, -1.0), (r.right(), r.bottom(), -1.0, -1.0)] {
        let path = Path::new()
            .move_to(cx_ - sx * 0.5, cy_ - sy * 0.5)
            .line_to(cx_ + sx * rad, cy_ - sy * 0.5)
            .line_to(cx_ + sx * rad, cy_)
            .curve_to((cx_ + sx * k, cy_), (cx_, cy_ + sy * k), cx_, cy_ + sy * rad)
            .line_to(cx_ - sx * 0.5, cy_ + sy * rad)
            .close();
        p.fill_path(&path, ground, 1.0);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum TileState {
    Rest,
    Hover,
    Selected,
    /// Selected and under the pointer.
    Focus,
}

/// A quick action over a hovered tile.
fn quick(p: &mut Painter, r: Rect, icon: &str, hot: bool) {
    p.rbox_a(r, 6.0, rgb(0x111214), if hot { 0.92 } else { 0.74 });
    p.icon(icon, 14.0, r.cx(), r.cy(), WHITE);
}

/// A tile: the picture, its marks, and under it the window's title and the program and time.
/// `mark` is a search word to mark in the two lines.
pub fn tile(p: &mut Painter, cx: &Cx, t: &Tile, state: TileState, mark: Option<&str>, with_day: bool) {
    let pal = cx.pal;
    let e = &ENTRIES[t.i];
    let ground = card(pal);
    let r = t.r;
    let selected = matches!(state, TileState::Selected | TileState::Focus);
    if selected {
        p.rbox(Rect::new(r.x - 5.0, r.y - 5.0, r.w + 10.0, r.h + CAPTION_H + 8.0), R_CARD, tint(pal, ground));
    } else if state == TileState::Hover {
        p.rbox(Rect::new(r.x - 5.0, r.y - 5.0, r.w + 10.0, r.h + CAPTION_H + 8.0), R_CARD, mix(ground, pal.text, 0.05));
    }
    let under = if selected { tint(pal, ground) } else if state == TileState::Hover { mix(ground, pal.text, 0.05) } else { ground };
    cx.shots.cover(p, t.i, r, R_SMALL);
    round_corners(p, r, R_SMALL, under);
    if selected {
        p.frame_dashed(r.inset(-1.0), R_SMALL + 1.0, 2.0, 1000.0, 0.0, pal.accent);
    } else {
        edge(p, pal, r);
    }
    let hot = matches!(state, TileState::Hover | TileState::Focus);
    if hot {
        let old = p.clip(r);
        p.gradient(Rect::new(r.x, r.y, r.w, 44.0), 0.0, BLACK, BLACK, Along::Y, 0.0);
        for i in 0..22 {
            p.fill_a(Rect::new(r.x, r.y + i as f32 * 2.0, r.w, 2.0), BLACK, 0.34 * (1.0 - i as f32 / 22.0));
        }
        p.restore(old);
        let mut x = r.right() - 6.0 - 26.0;
        for (k, icon) in [glyph::MORE, shell::I_STAR, glyph::COPY].iter().enumerate() {
            if r.w < 150.0 && k == 1 {
                continue;
            }
            quick(p, Rect::new(x, r.y + 6.0, 26.0, 26.0), icon, k == 2);
            x -= 30.0;
        }
    } else {
        shell::marks(p, r, t.i, false);
    }
    if hot {
        // The marks at the bottom stay; the star gives way to the quick actions.
        let mut x = r.x + 4.0;
        if let Some(len) = e.length {
            x += plate(p, x, r.bottom() - 4.0, Some(glyph::PLAY), len) + 4.0;
        }
        if e.hdr {
            plate(p, x, r.bottom() - 4.0, None, "HDR");
        }
    }
    // The tick: on a selected tile always, on the others while pointing or once any is chosen.
    let tick = Rect::new(r.x + 8.0, r.y + 8.0, 18.0, 18.0);
    if selected {
        p.rbox(tick.inset(-1.5), 5.5, WHITE);
        draw_tick(p, pal, tick, Tick { on: true, enabled: true, focused: false });
    } else if hot {
        p.rbox_a(tick, 4.0, rgb(0x111214), 0.5);
        p.frame_dashed(tick, 4.0, 1.5, 1000.0, 0.0, WHITE);
    }
    // Two lines.
    let ty = r.bottom() + 13.0;
    let mut x = r.x + 1.0;
    let room = r.w - 2.0;
    if e.annotated && room > 90.0 {
        p.icon(shell::I_PEN_MARK, 12.0, r.right() - 7.0, ty, pal.faint);
    }
    let title_room = if e.annotated { room - 18.0 } else { room };
    marked(p, pal, Face::Ui, T_BODY, x, ty, e.title, pal.text, title_room, mark);
    // In search results there are no day headings: the time alone today, the weekday before it
    // this week, the date in its place before that.
    let second = match (with_day, e.day) {
        (false, _) | (true, 0) => format!("{} · {}", e.app, e.time),
        (true, 1) => format!("{} · Tue {}", e.app, e.time),
        (true, 2) => format!("{} · Mon {}", e.app, e.time),
        (true, _) => format!("{} · 16 Dec", e.app),
    };
    marked(p, pal, Face::Ui, T_META, x, ty + 17.0, &second, pal.muted, room, mark);
    x += 0.0;
    let _ = x;
}

/// One line with the first match of `mark` on the toolkit's find colour.
#[allow(clippy::too_many_arguments)]
fn marked(p: &mut Painter, pal: &Palette, face: Face, size: f32, x: f32, cy: f32, text: &str, ink: Rgb, max: f32, mark: Option<&str>) {
    if let Some(m) = mark {
        if let Some(at) = text.to_lowercase().find(&m.to_lowercase()) {
            let before = p.measure(face, size, &text[..at]);
            let w = p.measure(face, size, &text[at..at + m.len()]);
            if before + w <= max {
                let c = if pal.dark { mix(card(pal), pal.find_mark, 0.45) } else { mix(card(pal), pal.find_mark, 0.55) };
                p.rbox(Rect::new(x + before - 1.0, cy - size * 0.72, w + 2.0, size * 1.44), 2.0, c);
            }
        }
    }
    p.text(face, size, x, cy, text, ink, max);
}

fn edge(p: &mut Painter, pal: &Palette, r: Rect) {
    let c = if pal.dark { WHITE } else { BLACK };
    p.frame_dashed(r, R_SMALL, p.px(), 1000.0, 0.0, mix(card(pal), c, if pal.dark { 0.14 } else { 0.16 }));
}

/// A day's heading: its name, the date, and how many.
fn group(p: &mut Painter, pal: &Palette, x: f32, y: f32, right: f32, day: usize, n: usize) {
    let cy = y + 14.0;
    let w = p.text(Face::Semibold, T_STRONG, x, cy, DAYS[day].0, pal.text, 200.0);
    p.text(Face::Ui, T_META, x + w + 10.0, cy + 0.5, DAYS[day].1, pal.muted, 260.0);
    let _ = (right, n);
}

pub struct Grid {
    pub card: Rect,
    pub tiles: Vec<Tile>,
    pub body: Rect,
}

/// The header's ordinary form: the list's name and count, and how it is sorted.
pub fn header(p: &mut Painter, cx: &Cx, card: Rect, name: &str, count: &str, with_filter: bool) {
    let pal = cx.pal;
    let cy = card.y + HEAD_CY;
    let mut x = card.x + S6;
    if with_filter {
        // No list at the left: the name is a menu of the kinds.
        let w = p.text(Face::Semibold, T_TITLE, x, cy, name, pal.text, card.w - 220.0);
        p.icon(glyph::DOWN, 14.0, x + w + 12.0, cy + 1.0, pal.muted);
        x += w + 28.0;
    } else {
        x += p.text(Face::Semibold, T_TITLE, x, cy, name, pal.text, card.w - 220.0) + 10.0;
    }
    p.text(Face::Ui, T_BODY, x, cy + 2.0, count, pal.muted, 200.0);
    let right = card.right() - S4;
    let label = "Newest first";
    let w = menu_button::menu_button_w(p, label, Kind::Subtle);
    let r = Rect::new(right - w, cy - 16.0, w, 32.0);
    menu_button::draw(p, pal, r, label, Kind::Subtle, button::Look::default());
}

/// The header while captures are selected: how many, what can be done with them, and the way
/// out. Copy leads.
pub fn selection_bar(p: &mut Painter, cx: &Cx, card: Rect, n: usize) {
    let pal = cx.pal;
    let cy = card.y + HEAD_CY;
    let close = Rect::new(card.x + S4, cy - 16.0, 32.0, 32.0);
    icon_btn(p, pal, close, glyph::CLOSE, St::Rest);
    p.text(Face::Semibold, T_TITLE, close.right() + S2, cy, &format!("{n} selected"), pal.text, 200.0);
    let wide = card.w >= 640.0;
    let mut right = card.right() - S4;
    let more = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
    icon_btn(p, pal, more, glyph::MORE, St::Rest);
    right = more.x - S1;
    let copy = btn_right(p, pal, right, cy, Some(glyph::COPY), "Copy", Kind::Primary, St::Rest);
    right = copy.x - S2;
    if wide {
        let save = btn_right(p, pal, right, cy, Some(glyph::SAVE_AS), "Save as…", Kind::Secondary, St::Rest);
        right = save.x - S2;
    }
    let drag = drag_chip(p, cx, right, cy, 1, super::ds::card(pal), true, St::Rest);
    right = drag.x - S2;
    for icon in [glyph::DELETE, shell::I_STAR] {
        let r = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
        icon_btn(p, pal, r, icon, St::Rest);
        right = r.x;
    }
}

/// The window of the library with nothing in its card but the card.
pub fn frame(p: &mut Painter, cx: &Cx, title: Title, side: usize) -> Rect {
    shell::title(p, cx, title);
    let left = if cx.w >= SIDE_FROM { SIDE_W } else { 0.0 };
    if left > 0.0 {
        shell::library_side(p, cx, side);
    }
    shell::card(p, cx, left)
}

/// The tiles of `items` (indexes into the library, newest first) laid out by day under the
/// header. Draws the day headings; returns the tiles.
pub fn lay(p: &mut Painter, cx: &Cx, card: Rect, items: &[usize]) -> Vec<Tile> {
    let pal = cx.pal;
    let pad = if card.w < 600.0 { S4 } else { S6 };
    let (x, width) = (card.x + pad, card.w - 2.0 * pad - 4.0);
    let h = if card.w < 600.0 { 112.0 } else if card.w >= 1200.0 { 156.0 } else { TILE_H };
    let mut y = card.y + HEAD_H + S1;
    let mut tiles = Vec::new();
    let mut k = 0;
    while k < items.len() && y < cx.h {
        let day = ENTRIES[items[k]].day;
        let n = items[k..].iter().take_while(|i| ENTRIES[**i].day == day).count();
        group(p, pal, x, y, x + width, day, n);
        y += GROUP_H;
        let (mut t, end) = justify(&items[k..k + n], x, y, width, h);
        tiles.append(&mut t);
        y = end + S2;
        k += n;
    }
    tiles
}

/// Search results: one flow, newest first, with no day headings (a few hits a day would leave
/// a heading over every tile); each tile's second line names its day instead.
pub fn lay_flat(cx: &Cx, card: Rect, items: &[usize]) -> Vec<Tile> {
    let pad = if card.w < 600.0 { S4 } else { S6 };
    let (x, width) = (card.x + pad, card.w - 2.0 * pad - 4.0);
    let h = if card.w < 600.0 { 112.0 } else if card.w >= 1200.0 { 156.0 } else { TILE_H };
    let _ = cx;
    justify(items, x, card.y + HEAD_H + S2, width, h).0
}

pub fn scrollbar(p: &mut Painter, pal: &Palette, card: Rect, cx: &Cx) {
    draw_scrollbar(
        p,
        pal,
        Rect::new(card.right() - 10.0, card.y + HEAD_H, 8.0, cx.h - card.y - HEAD_H - 4.0),
        Rect::new(card.right() - 7.0, card.y + HEAD_H + 4.0, 3.0, (cx.h - card.y) * 0.32),
        false,
    );
}

/// The grid: three captures selected (the header is their bar), the pointer on a fourth.
pub fn grid(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let card = frame(p, cx, Title::default(), 0);
    let all: Vec<usize> = (0..ENTRIES.len()).collect();
    let old = p.clip(Rect::new(card.x + 1.0, card.y + HEAD_H, card.w, card.h));
    let tiles = lay(p, cx, card, &all);
    for t in &tiles {
        let state = match t.i {
            1 | 5 | 6 => TileState::Selected,
            4 => TileState::Hover,
            _ => TileState::Rest,
        };
        tile(p, cx, t, state, None, false);
    }
    p.restore(old);
    selection_bar(p, cx, card, 3);
    scrollbar(p, pal, card, cx);
}

/// The grid at rest: nothing selected, the pointer on one tile.
pub fn grid_rest(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let card = frame(p, cx, Title::default(), 0);
    let all: Vec<usize> = (0..ENTRIES.len()).collect();
    let old = p.clip(Rect::new(card.x + 1.0, card.y + HEAD_H, card.w, card.h));
    let tiles = lay(p, cx, card, &all);
    for t in &tiles {
        let state = if t.i == 2 { TileState::Hover } else { TileState::Rest };
        tile(p, cx, t, state, None, false);
    }
    p.restore(old);
    header(p, cx, card, "All captures", "214", cx.w < SIDE_FROM);
    scrollbar(p, pal, card, cx);
}

/// Search: the query in the title row, what matched in the card, the words marked.
pub fn search(p: &mut Painter, cx: &Cx) {
    let card = frame(p, cx, Title { query: Some("fennel"), search_focus: true, ..Default::default() }, 0);
    let hits: Vec<usize> = (0..ENTRIES.len()).filter(|i| ENTRIES[*i].app == "Fennel").collect();
    let old = p.clip(Rect::new(card.x + 1.0, card.y + HEAD_H, card.w, card.h));
    let tiles = lay_flat(cx, card, &hits);
    for t in &tiles {
        tile(p, cx, t, TileState::Rest, Some("Fennel"), true);
    }
    p.restore(old);
    header(p, cx, card, "Results", "5 of 214 for “fennel”", false);
}

/// Search with nothing found.
pub fn no_results(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let card = frame(p, cx, Title { query: Some("quartely report"), search_focus: true, ..Default::default() }, 0);
    header(p, cx, card, "Results", "0 of 214", false);
    let (mx, my) = (card.cx(), card.y + card.h * 0.44);
    dot(p, mx, my - 44.0, 28.0, mix(super::ds::card(pal), pal.text, 0.06));
    p.icon(glyph::SEARCH, 24.0, mx, my - 44.0, pal.muted);
    p.text_center(Face::Semibold, 16.0, Rect::new(card.x, my, card.w, 24.0), "No capture matches “quartely report”", pal.text);
    p.text_center(Face::Ui, T_BODY, Rect::new(card.x, my + 28.0, card.w, 20.0), "Search reads window titles, program names and dates.", pal.muted);
    let w = button::width(p, "Clear search", Kind::Secondary);
    let r = Rect::new(mx - w / 2.0, my + 64.0, w, 32.0);
    button::draw(p, pal, r, "Clear search", Kind::Secondary, button::Look::default());
}
