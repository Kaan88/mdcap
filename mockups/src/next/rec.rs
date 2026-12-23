//! Recording outside the main window (`docs/ui-design-overlay.md`, "Recording"): choosing, the
//! countdown, the frame and its bar while recording and while paused, the pill of a full-screen
//! recording, and asking before a discard.

use std::time::Instant;

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, Shade, mix, rgb};
use mdshared_ui::glyph;
use mdshared_ui::meter::{LevelMeter, draw_meter};
use mdshared_ui::theme::Palette;

use super::desk::*;
use super::ds::*;
use super::overlay::{CELL_W, DOCK_H, GAP, I_POINTER};

/// The frame of a recording, and its marks.
pub const REC: Rgb = RED;

/// A button in recording red: the toolkit's button with another fill.
fn red_button(p: &mut Painter, r: Rect, square: bool, label: &str) {
    p.rbox(r, button::RADIUS, REC);
    let tw = p.measure(Face::Semibold, T_BODY, label);
    let x = r.cx() - (tw + 18.0) / 2.0;
    if square {
        p.rbox(Rect::new(x, r.cy() - 5.0, 10.0, 10.0), 2.0, WHITE);
    } else {
        dot(p, x + 5.0, r.cy(), 5.0, WHITE);
    }
    p.text(Face::Semibold, T_BODY, x + 18.0, r.cy(), label, WHITE, tw + 2.0);
}

fn red_width(p: &mut Painter, label: &str) -> f32 {
    p.measure(Face::Semibold, T_BODY, label) + 18.0 + 28.0
}

fn region(d: &Desk) -> Rect {
    d.content
}

/// A bar centred under `sel` (over it, or inside, as the dock goes), `w` wide.
fn bar_rect(sel: Rect, w: f32) -> Rect {
    let x = (sel.cx() - w / 2.0).round().clamp(8.0, W - 8.0 - w);
    let y = if sel.bottom() + GAP + 2.0 + DOCK_H + 8.0 <= WORK.bottom() { sel.bottom() + GAP + 2.0 } else { sel.bottom().min(WORK.bottom()) - 16.0 - DOCK_H };
    Rect::new(x, y, w, DOCK_H)
}

/// Choosing: the selection in recording red, and under it what will be recorded with it: sound,
/// the pointer, the rate, the countdown, and (only where the PC offers them) format and HDR.
pub fn choose(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Video, None);
    let sel = region(&d);
    dim(p, Some(sel));
    frame(p, sel, 1.0, REC);
    handles(p, sel, REC);
    tag_over(p, sel, &[Bit::Dot(REC), Bit::T("800 × 450")]);
    let labels: [(Option<&str>, &str, bool, Cell); 6] = [
        (Some(glyph::SPEAKER), "System sound", true, Cell::Rest),
        (Some(I_POINTER), "Pointer", false, Cell::On),
        (None, "60 fps", true, Cell::Rest),
        (Some(glyph::CLOCK), "3 s", false, Cell::On),
        (None, "HEVC", true, Cell::Rest),
        (None, "HDR", false, Cell::On),
    ];
    let rec_w = red_width(p, "Record");
    let mut w = 6.0;
    for (icon, label, chev, _) in &labels {
        w += 10.0 + if icon.is_some() { 22.0 } else { 0.0 } + p.measure(Face::Ui, T_BODY, label) + if *chev { 20.0 } else { 0.0 } + 10.0 + 2.0;
    }
    w += 9.0 + 9.0 + 6.0 + rec_w + 6.0 + CELL_W + 4.0;
    let rect = bar_rect(sel, w);
    panel(p, pal, rect, R_DOCK);
    let cy = rect.cy();
    let mut x = rect.x + 6.0;
    for (i, (icon, label, chev, st)) in labels.iter().enumerate() {
        if i == 4 {
            divider(p, pal, x + 3.0, cy);
            x += 9.0;
        }
        x += value_cell(p, pal, x, cy, *icon, label, *chev, *st) + 2.0;
    }
    divider(p, pal, x + 3.0, cy);
    x += 9.0 + 6.0;
    red_button(p, Rect::new(x, cy - 16.0, rec_w, 32.0), false, "Record");
    x += rec_w + 6.0;
    cell(p, pal, Rect::new(x, rect.y + 4.0, CELL_W, CELL_W), glyph::CLOSE, Cell::Rest);
}

/// The countdown: the number in the middle of the region, a ring that empties round it.
pub fn countdown(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Video, None);
    let sel = region(&d);
    dim(p, Some(sel));
    frame(p, sel, 2.0, REC);
    let (mx, my) = (sel.cx(), sel.cy());
    let disc = Rect::new(mx - 44.0, my - 44.0, 88.0, 88.0);
    p.soft_shadow(disc, 44.0, &[Shade::new(0.0, 8.0, 24.0, 0.45)], 1.0);
    tag_ground(p, disc, 44.0);
    p.ring(mx, my, 38.0, 3.0, WHITE, 0.16);
    p.arc(mx, my, 38.0, 3.0, 0.0, 2.0 / 3.0, REC, 1.0);
    p.text_center(Face::Semibold, 40.0, disc, "2", WHITE);
    let hint = [Bit::Soft("Esc cancels")];
    let hw = tag_width(p, &hint);
    tag(p, mx - hw / 2.0, disc.bottom() + 12.0, &hint);
}

/// What the bar shows while a recording runs.
#[derive(Clone, Copy, PartialEq)]
pub enum Run {
    Recording,
    Paused,
    /// Asking before the recording is thrown away.
    Discard,
    /// The sound that was asked for is gone.
    SoundLost,
}

fn level(p: &mut Painter, pal: &Palette, x: f32, cy: f32, v: f32, lost: bool) -> f32 {
    p.icon(if lost { glyph::MUTED } else { glyph::SPEAKER }, 16.0, x + 8.0, cy, if lost { AMBER_DEEP } else { pal.muted });
    let m = Rect::new(x + 22.0, cy - 2.0, 40.0, 4.0);
    let mut meter = LevelMeter::new();
    let now = Instant::now();
    if !lost {
        meter.update(now, v);
    }
    draw_meter(p, pal, m, &meter, now, false);
    62.0
}

/// The recording bar's content laid into a panel at `rect.x, rect.y`; returns the width used.
/// `pill` is the full-screen form: the same parts, rounder.
fn run_bar(p: &mut Painter, pal: &Palette, at: (f32, f32), centre: Option<f32>, run: Run, pill: bool) -> Rect {
    let stop_w = red_width(p, "Stop");
    let time_w = p.measure(Face::Mono, T_BODY, "00:00") + 2.0;
    let radius = if pill { DOCK_H / 2.0 } else { R_DOCK };
    if run == Run::Discard {
        let q = "Discard this recording?";
        let qw = p.measure(Face::Semibold, T_BODY, q);
        let kw = button::width(p, "Keep", Kind::Secondary);
        let dw = button::width(p, "Discard", Kind::Destructive);
        let w = 16.0 + qw + 16.0 + kw + 8.0 + dw + 6.0;
        let x = centre.map(|c| (c - w / 2.0).round()).unwrap_or(at.0);
        let rect = Rect::new(x, at.1, w, DOCK_H);
        panel(p, pal, rect, radius);
        let cy = rect.cy();
        p.text(Face::Semibold, T_BODY, rect.x + 16.0, cy, q, pal.text, qw + 2.0);
        let mut bx = rect.x + 16.0 + qw + 16.0;
        button::draw(p, pal, Rect::new(bx, cy - 16.0, kw, 32.0), "Keep", Kind::Secondary, button::Look::default());
        bx += kw + 8.0;
        button::draw(p, pal, Rect::new(bx, cy - 16.0, dw, 32.0), "Discard", Kind::Destructive, button::Look::default());
        return rect;
    }
    let state = match run {
        Run::Paused => "Paused",
        Run::SoundLost => "No sound from Reel",
        _ => "",
    };
    let state_w = if state.is_empty() { 0.0 } else { p.measure(Face::Ui, T_META, state) + 10.0 };
    let w = 14.0 + 10.0 + 8.0 + time_w + 8.0 + state_w + 9.0 + 62.0 + 9.0 + 9.0 + CELL_W + 4.0 + stop_w + 4.0 + CELL_W + 4.0;
    let x = centre.map(|c| (c - w / 2.0).round()).unwrap_or(at.0);
    let rect = Rect::new(x, at.1, w, DOCK_H);
    panel(p, pal, rect, radius);
    let cy = rect.cy();
    let mut x = rect.x + 14.0;
    if run == Run::Paused {
        p.ring(x + 5.0, cy, 4.25, 1.5, pal.muted, 1.0);
    } else {
        dot(p, x + 5.0, cy, 5.0, REC);
    }
    x += 18.0;
    p.text(Face::Mono, T_BODY, x, cy, if run == Run::Paused { "0:12" } else { "0:41" }, pal.text, time_w);
    x += time_w + 8.0;
    if !state.is_empty() {
        let ink = if run == Run::SoundLost { if pal.dark { AMBER } else { rgb(0x8A5600) } } else { pal.muted };
        x += p.text(Face::Ui, T_META, x, cy, state, ink, 200.0) + 10.0;
    }
    divider(p, pal, x, cy);
    x += 9.0;
    x += level(p, pal, x, cy, if run == Run::Paused { 0.0 } else { 0.42 }, run == Run::SoundLost) + 9.0;
    divider(p, pal, x - 4.0, cy);
    x += 5.0;
    let pause = Rect::new(x, rect.y + 4.0, CELL_W, CELL_W);
    if run == Run::Paused {
        cell(p, pal, pause, glyph::PLAY, Cell::On);
    } else {
        cell(p, pal, pause, glyph::PAUSE, Cell::Rest);
    }
    x += CELL_W + 4.0;
    red_button(p, Rect::new(x, cy - 16.0, stop_w, 32.0), true, "Stop");
    x += stop_w + 4.0;
    cell(p, pal, Rect::new(x, rect.y + 4.0, CELL_W, CELL_W), glyph::DELETE, Cell::Rest);
    rect
}

fn recording_in(p: &mut Painter, cx: &Cx, run: Run) {
    let pal = cx.pal;
    let d = desk(p, cx, pal.dark, Front::Video, Some(if run == Run::Paused { "0:12" } else { "0:41" }));
    let sel = region(&d);
    // The desktop is live. The frame lies just outside the region and is left out of the file.
    if run == Run::Paused {
        frame_dashed(p, sel, 2.0, WHITE);
    } else {
        frame(p, sel, 2.0, REC);
    }
    let y = bar_rect(sel, 10.0).y;
    run_bar(p, pal, (0.0, y), Some(sel.cx()), run, false);
}

/// Recording: the frame and the bar hanging under it.
pub fn recording(p: &mut Painter, cx: &Cx) {
    recording_in(p, cx, Run::Recording);
}
pub fn paused(p: &mut Painter, cx: &Cx) {
    recording_in(p, cx, Run::Paused);
}
pub fn discard(p: &mut Painter, cx: &Cx) {
    recording_in(p, cx, Run::Discard);
}
pub fn sound_lost(p: &mut Painter, cx: &Cx) {
    recording_in(p, cx, Run::SoundLost);
}

/// A whole display being recorded: no frame, and the bar as a pill at the top middle, opened by
/// the pointer.
pub fn screen(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Video, Some("0:41"));
    let r = run_bar(p, pal, (0.0, 8.0), Some(W / 2.0), Run::Recording, true);
    arrow_pointer(p, r.x + 148.0, r.y + 30.0);
}

/// The same pill two seconds after the pointer left it: the time alone.
pub fn screen_rest(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    desk(p, cx, pal.dark, Front::Video, Some("0:41"));
    let tw = p.measure(Face::Mono, T_META, "0:41");
    let w = 12.0 + 8.0 + 8.0 + tw + 12.0;
    let r = Rect::new(((W - w) / 2.0).round(), 8.0, w, 26.0);
    panel(p, pal, r, 13.0);
    dot(p, r.x + 16.0, r.cy(), 4.0, REC);
    p.text(Face::Mono, T_META, r.x + 28.0, r.cy(), "0:41", pal.text, tw + 2.0);
    let _ = mix;
}
