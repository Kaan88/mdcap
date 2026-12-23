//! The states round the two main screens: nothing captured yet, loading, a capture that can
//! only be looked at, a save that failed, and the menus.

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::infobar::{ActionKind, InfoBar, Severity, draw_infobar};
use mdshared_ui::menu::{Item, Menu};
use mdshared_ui::overlay::Bubble;
use mdshared_ui::slider::draw_progress_indeterminate_at;

use super::content::{ENTRIES, WEB};
use super::ds::*;
use super::editor::{self, Deliver, Tool};
#[allow(unused_imports)]
use mdshared_ui::menu::MarkedItem;
use super::library::{self, TileState};
use super::shell::{self, I_CAMERA, I_VIDEO, Title, row};

/// First run: nothing in the library. The one screen whose primary button is a capture.
pub fn empty(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    shell::title(p, cx, Title::default());
    let wide = cx.w >= library::SIDE_FROM;
    if wide {
        let kinds = [
            row(shell::I_APPS, "All captures", "0"),
            row(I_CAMERA, "Screenshots", "0"),
            row(I_VIDEO, "Recordings", "0"),
            row(shell::I_STAR, "Starred", "0"),
            row(shell::I_PEN_MARK, "Annotated", "0"),
        ];
        shell::rows(p, cx, TITLE_H + S1, &kinds, Some(0), None);
        shell::storage(p, cx, "0 of 20 GB", 0.0);
    }
    let card = shell::card(p, cx, if wide { SIDE_W } else { 0.0 });
    let ground = super::ds::card(pal);
    let mx = card.cx();
    let top = (card.y + (card.h - 356.0) / 2.0).round();
    // The mark: a selection's corners round a camera.
    let m = Rect::new(mx - 36.0, top, 72.0, 72.0);
    p.rbox(m, 18.0, tint(pal, ground));
    p.icon(I_CAMERA, 32.0, m.cx(), m.cy(), pal.accent);
    p.text_center(Face::Semibold, T_TITLE, Rect::new(card.x, top + 92.0, card.w, 28.0), "Nothing captured yet", pal.text);
    p.text_center(Face::Ui, T_BODY, Rect::new(card.x, top + 124.0, card.w, 20.0), "Captures land here. mdcap waits in the tray, so these work anywhere:", pal.muted);
    // The keys, as a small table: caps right-aligned to a centre line, what they do after it.
    let lines: [(&[&str], &str); 3] = [
        (&["PrtSc"], "Select a region or a window"),
        (&["Win", "Shift", "S"], "The same, on Windows' own key"),
        (&["Win", "Shift", "R"], "Record a region"),
    ];
    let axis = mx - 44.0;
    for (i, (caps, what)) in lines.iter().enumerate() {
        let cy = top + 176.0 + i as f32 * 34.0;
        let mut w = 0.0;
        for k in caps.iter() {
            w += (p.measure(Face::Ui, T_META, k) + 14.0).max(24.0) + 4.0;
        }
        keys(p, pal, axis - w + 4.0, cy, caps, ground);
        p.text(Face::Ui, T_BODY, axis + S4, cy, what, pal.text, 280.0);
    }
    let by = top + 176.0 + 3.0 * 34.0 + 28.0;
    let a = button::width_with_icon(p, "New screenshot", Kind::Primary);
    let b = button::width_with_icon(p, "Record", Kind::Secondary);
    let x = mx - (a + S2 + b) / 2.0;
    btn_left(p, pal, x, by, Some(I_CAMERA), "New screenshot", Kind::Primary, St::Rest);
    btn_left(p, pal, x + a + S2, by, Some(I_VIDEO), "Record", Kind::Secondary, St::Rest);
    p.text_center(Face::Ui, T_META, Rect::new(card.x, by + 36.0, card.w, 18.0), "Change the keys in Settings.", pal.muted);
}

/// The library while its thumbnails are read: the layout is known, the pictures are not.
pub fn loading(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let card = library::frame(p, cx, Title::default(), 0);
    let ground = super::ds::card(pal);
    let all: Vec<usize> = (0..ENTRIES.len()).collect();
    let old = p.clip(Rect::new(card.x + 1.0, card.y + library::HEAD_H, card.w, card.h));
    let tiles = library::lay(p, cx, card, &all);
    for (k, t) in tiles.iter().enumerate() {
        if k < 3 {
            library::tile(p, cx, t, TileState::Rest, None, false);
            continue;
        }
        let c = mix(ground, pal.text, if pal.dark { 0.07 } else { 0.06 });
        p.rbox(t.r, R_SMALL, c);
        p.rbox(Rect::new(t.r.x + 1.0, t.r.bottom() + 9.0, (t.r.w * 0.62).min(150.0), 9.0), 4.5, c);
        p.rbox(Rect::new(t.r.x + 1.0, t.r.bottom() + 26.0, (t.r.w * 0.4).min(96.0), 8.0), 4.0, c);
    }
    p.restore(old);
    library::header(p, cx, card, "All captures", "214", cx.w < library::SIDE_FROM);
    // The thin bar under the header: the toolkit's progress without an end.
    draw_progress_indeterminate_at(p, pal, Rect::new(card.x + 1.0, card.y + library::HEAD_H - 2.0, card.w - 1.0, 2.0), Some(0.38));
}

/// A capture being opened: its thumbnail stands in, blurred, until the picture is decoded.
pub fn opening(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let mut bar = editor::web_bar(cx, "Opening…");
    bar.deliver = Deliver::Locked;
    let parts = editor::base(p, cx, &bar, Title::default());
    p.blur_in_place(parts.pic, 0.0, 14.0, super::ds::stage(pal), 0.25);
    let (mx, my) = (parts.pic.cx(), parts.pic.cy());
    dot(p, mx, my, 24.0, mix(BLACK, WHITE, 0.08));
    p.ring(mx, my, 11.0, 2.5, WHITE, 0.28);
    p.arc(mx, my, 11.0, 2.5, 0.08, 0.36, WHITE, 1.0);
    draw_progress_indeterminate_at(p, pal, Rect::new(parts.card.x + 1.0, parts.card.y + BAR_H - 1.0, parts.card.w - 1.0, 2.0), Some(0.55));
}

fn with_bar(p: &mut Painter, cx: &Cx, bar: &InfoBar, locked: bool, state: &'static str) {
    let pal = cx.pal;
    shell::title(p, cx, Title::default());
    let left = if cx.w >= editor::STRIP_FROM { STRIP_W } else { 0.0 };
    if left > 0.0 {
        shell::strip(p, cx, WEB, None);
    }
    let card = shell::card(p, cx, left);
    let mut b = editor::web_bar(cx, state);
    if locked {
        b.deliver = Deliver::Locked;
    }
    editor::command_bar(p, cx, card, &b);
    let full = editor::stage_rect(card);
    p.fill(full, super::ds::stage(pal));
    // The bar lies on the stage, 12 from its edges, and the picture is fitted under it.
    let w = (full.w - 2.0 * S3).min(760.0);
    let h = bar.height(p, w);
    let r = Rect::new((full.cx() - w / 2.0).round(), full.y + S3, w, h);
    let stage = Rect::new(full.x, r.bottom() - S2, full.w, full.bottom() - r.bottom() + S2);
    let pic = editor::fit(stage, ENTRIES[WEB].aspect(), 1624.0, if locked { 56.0 } else { editor::dock_room(cx.h) - 44.0 });
    lift(p, pal, pic);
    cx.shots.draw(p, WEB, pic, 0.0);
    if !locked {
        editor::annotations(p, pal, pic, false);
    }
    draw_infobar(p, pal, r, bar, None);
    if !locked {
        editor::dock(p, pal, full, Tool::Select, None, true);
    }
    editor::zoom(p, pal, full, &editor::zoom_text(pic));
}

/// A capture that can be looked at and nothing more: why, and what still works.
pub fn view_only(p: &mut Painter, cx: &Cx) {
    let bar = InfoBar::new(
        Severity::Warning,
        "View only",
        "Never confirmed, so it can’t be copied, saved or annotated. The copy in your Screenshots folder is not affected.",
    )
    .action_with(1, "Show the copy", ActionKind::Secondary)
    .side_actions(true)
    .closable(false);
    with_bar(p, cx, &bar, true, "View only");
}

/// Saving the annotations failed: what happened, and the two ways on.
pub fn save_failed(p: &mut Painter, cx: &Cx) {
    let bar = InfoBar::new(
        Severity::Error,
        "Changes not saved",
        "The disk the library is on is full. Your annotations are still here; nothing was lost.",
    )
    .action_with(1, "Try again", ActionKind::Secondary)
    .action_with(2, "Discard changes", ActionKind::Subtle)
    .side_actions(true)
    .closable(false);
    with_bar(p, cx, &bar, false, "Not saved");
}

/// The menu of a capture in the grid (right click, the Menu key, or its More button).
pub fn context_menu(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let card = library::frame(p, cx, Title::default(), 0);
    let all: Vec<usize> = (0..ENTRIES.len()).collect();
    let old = p.clip(Rect::new(card.x + 1.0, card.y + library::HEAD_H, card.w, card.h));
    let tiles = library::lay(p, cx, card, &all);
    let mut at = (0.0, 0.0);
    for t in &tiles {
        let state = if t.i == 1 { TileState::Selected } else { TileState::Rest };
        if t.i == 1 {
            at = (t.r.x + t.r.w * 0.55, t.r.y + t.r.h * 0.5);
        }
        library::tile(p, cx, t, state, None, true);
    }
    p.restore(old);
    library::selection_bar(p, cx, card, 1);
    let items = vec![
        Item::new(1u32, "Open").hint("Enter").icon(glyph::OPEN),
        Item::new(2, "Copy").hint("Ctrl+C").icon(glyph::COPY).sep(),
        Item::new(3, "Copy as a file").hint("Ctrl+Shift+C"),
        Item::new(4, "Copy path"),
        Item::new(5, "Copy Markdown link"),
        Item::new(6, "Save as…").hint("Ctrl+S").icon(glyph::SAVE_AS).sep(),
        Item::new(7, "Pin to the screen").hint("P").icon(glyph::PIN),
        Item::new(8, "Remove the star").hint("S").icon(shell::I_STAR),
        Item::new(9, "Show in the folder").icon(glyph::FOLDER_OPEN),
        Item::new(10, "Delete").hint("Del").icon(glyph::DELETE).sep(),
    ];
    let n = items.len();
    let marked = items.into_iter().enumerate().map(|(i, it)| if i + 1 == n { it.danger() } else { it.into() });
    let mut menu = Menu::new_marked(marked, at.0, at.1, false);
    menu.place(p, cx.w, cx.h);
    menu.highlight(1);
    menu.draw(p, pal, cx.w, cx.h);
}

/// The editor's More menu: everything that is not worth a button.
pub fn more_menu(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let mut bar = editor::web_bar(cx, "Saved");
    bar.more_open = true;
    let parts = editor::base(p, cx, &bar, Title::default());
    editor::annotations(p, pal, parts.pic, false);
    editor::dock(p, pal, parts.stage, Tool::Select, None, true);
    editor::zoom(p, pal, parts.stage, &editor::zoom_text(parts.pic));
    let items = vec![
        Item::new(1u32, "Copy as a file").hint("Ctrl+Shift+C").icon(mdcap_draw::icons::COPY_FILE),
        Item::new(2, "Copy path"),
        Item::new(3, "Copy Markdown link"),
        Item::new(4, "Pin to the screen").hint("P").icon(glyph::PIN).sep(),
        Item::new(5, "Show in the folder").icon(glyph::FOLDER_OPEN),
        Item::new(6, "Export as…").icon(glyph::DOWNLOAD),
        Item::new(7, "Fit to the window").hint("Ctrl+0").icon(mdcap_draw::icons::FIT).sep(),
        Item::new(8, "Actual size").hint("Ctrl+1"),
        Item::new(9, "Details").hint("Alt+Enter").icon(glyph::INFO).sep(),
        Item::new(10, "Delete").hint("Del").icon(glyph::DELETE).sep(),
    ];
    let n = items.len();
    let marked = items.into_iter().enumerate().map(|(i, it)| if i + 1 == n { it.danger() } else { it.into() });
    let more = parts.bar.more;
    let mut menu = Menu::new_marked(marked, more.right(), more.bottom() + 4.0, true);
    menu.place(p, cx.w, cx.h);
    menu.draw(p, pal, cx.w, cx.h);
}

/// The Capture menu of the title row, and a tooltip: the two other things that float.
pub fn capture_menu(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let rects = shell::title(p, cx, Title { capture_open: true, ..Default::default() });
    let left = STRIP_W;
    shell::strip(p, cx, WEB, Some(2));
    let card = shell::card(p, cx, left);
    let bar = editor::web_bar(cx, "Saved");
    editor::command_bar(p, cx, card, &bar);
    let stage = editor::stage_rect(card);
    p.fill(stage, super::ds::stage(pal));
    let pic = editor::fit(stage, ENTRIES[WEB].aspect(), 1624.0, editor::dock_room(cx.h));
    lift(p, pal, pic);
    cx.shots.draw(p, WEB, pic, 0.0);
    editor::annotations(p, pal, pic, false);
    let tip = "Spotlight · G";
    let d = editor::dock(p, pal, stage, Tool::Select, Some(tip), true);
    editor::zoom(p, pal, stage, &editor::zoom_text(pic));
    if let Some((r, _, _)) = d.cells.iter().find(|c| c.2 == tip) {
        Bubble::tip(p, tip, *r, cx.w, cx.h).draw(p, pal);
    }
    let items = vec![
        Item::new(1u32, "Region or window").hint("PrtSc").icon(I_CAMERA),
        Item::new(2, "Whole screen"),
        Item::new(3, "Scrolling capture…"),
        Item::new(4, "Last region again").hint("Ctrl+Shift+PrtSc"),
        Item::new(5, "Record a region").hint("Win+Shift+R").icon(I_VIDEO).sep(),
        Item::new(6, "Record the whole screen"),
        Item::new(7, "After 3 seconds").icon(glyph::CLOCK).sep().checked(false),
    ];
    let c = rects.capture;
    let mut menu = Menu::new(items, c.x, c.bottom() + 4.0, false);
    menu.place(p, cx.w, cx.h);
    menu.draw(p, pal, cx.w, cx.h);
}
