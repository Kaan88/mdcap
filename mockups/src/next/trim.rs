//! A recording: the picture on the stage, and under it the timeline with its frames, its sound,
//! the kept ends and the pieces cut from the middle. One primary button: Export.

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::menu_button::{self, SplitLook};
use mdshared_ui::dropdown::{self, DROPDOWN_H, Dropdown, draw_dropdown};
use mdshared_ui::gfx::{Face, Hatch, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::segments::{self, SEGMENT_H, draw_selector};
use mdshared_ui::theme::Palette;
use mdshared_ui::waveform::{self, PeakBuilder};

use super::content::{self, ENTRIES, VIDEO};
use super::ds::*;
use super::editor::{STRIP_FROM, stage_rect};
use super::shell::{self, I_CAMERA, Title};

/// The timeline panel's height: the transport row, the ruler, the frames, the sound, the
/// summary.
pub const PANEL_H: f32 = 196.0;
pub const PANEL_SHORT: f32 = 152.0;

struct Bar {
    export: Rect,
}

fn command_bar(p: &mut Painter, cx: &Cx, card: Rect, open: bool) -> Bar {
    let pal = cx.pal;
    let e = &ENTRIES[VIDEO];
    let cy = card.y + BAR_H / 2.0;
    let mut right = card.right() - S3;
    let more = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
    icon_btn(p, pal, more, glyph::MORE, St::Rest);
    right = more.x - S1;
    let w = menu_button::split_button_w(p, "Export", Kind::Primary);
    let export = Rect::new(right - w, cy - 16.0, w, 32.0);
    let look = SplitLook { chevron: button::Look { open, ..Default::default() }, ..Default::default() };
    menu_button::draw_split(p, pal, export, "Export", Kind::Primary, look);
    right = export.x - S2;
    if card.w >= 760.0 {
        let frame = btn_right(p, pal, right, cy, Some(I_CAMERA), "Save frame", Kind::Secondary, St::Rest);
        right = frame.x - S1;
    } else {
        let frame = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
        icon_btn(p, pal, frame, I_CAMERA, St::Rest);
        right = frame.x;
    }
    let drag = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
    icon_btn(p, pal, drag, shell::I_DRAG_OUT, St::Rest);
    right = drag.x - S2;
    vline(p, pal.line, right, cy - 10.0, 20.0);
    right -= S2;
    let star_r = Rect::new(right - 32.0, cy - 16.0, 32.0, 32.0);
    icon_btn(p, pal, star_r, shell::I_STAR, St::Rest);
    right = star_r.x - S3;
    let mut x = card.x + S4;
    if cx.w < STRIP_FROM {
        let back = Rect::new(card.x + S2, cy - 16.0, 32.0, 32.0);
        icon_btn(p, pal, back, glyph::BACK, St::Rest);
        x = back.right() + S2;
    }
    p.text(Face::Semibold, T_STRONG, x, cy - 8.0, e.title, pal.text, right - x);
    let meta = if card.w >= 860.0 {
        format!("{} · Today {} · {} · 60 fps · H.264 · HDR · 48.2 MB", e.app, e.time, e.pixels())
    } else {
        format!("{} · {} · 48.2 MB", e.app, e.time)
    };
    p.text(Face::Ui, T_META, x, cy + 10.0, &meta, pal.muted, right - x);
    hline(p, pal.line, card.x + 1.0, card.y + BAR_H, card.w);
    Bar { export }
}

/// The transport's round Play button: the text colour, not the accent (Export keeps that).
fn play(p: &mut Painter, pal: &Palette, cx_: f32, cy: f32) {
    dot(p, cx_, cy, 16.0, pal.text);
    p.icon(glyph::PLAY, 14.0, cx_ + 1.0, cy, card(pal));
}

/// Seconds as "0:14.2".
fn clock(t: f32) -> String {
    format!("{}:{:04.1}", (t / 60.0) as u32, t % 60.0)
}

const LENGTH: f32 = 41.0;
const KEPT_FROM: f32 = 2.6;
const KEPT_TO: f32 = 37.8;
const CUT: (f32, f32) = (17.5, 21.3);
const MARKED: (f32, f32) = (27.0, 30.2);
const HEAD: f32 = 14.2;

fn timeline(p: &mut Painter, cx: &Cx, panel: Rect) {
    let pal = cx.pal;
    let ground = card(pal);
    let short = panel.h < PANEL_H;
    let pad = if panel.w < 560.0 { S3 } else { S6 };
    // The transport row.
    let ty = panel.y + 28.0;
    let mut x = panel.x + pad;
    icon_btn(p, pal, Rect::new(x, ty - 16.0, 32.0, 32.0), glyph::BACK, St::Rest);
    play(p, pal, x + 32.0 + 4.0 + 16.0, ty);
    icon_btn(p, pal, Rect::new(x + 72.0, ty - 16.0, 32.0, 32.0), glyph::FORWARD, St::Rest);
    x += 72.0 + 32.0 + S3;
    let tw = p.text(Face::Mono, T_BODY, x, ty, &clock(HEAD), pal.text, 80.0);
    p.text(Face::Mono, T_BODY, x + tw, ty, &format!(" / {}", clock(LENGTH)), pal.muted, 100.0);
    let mut right = panel.right() - pad;
    // Sound and speed at the right; the cutting buttons before them.
    let sp = Rect::new(right - 40.0, ty - 16.0, 40.0, 32.0);
    p.text_center(Face::Ui, T_BODY, sp, "1×", pal.text);
    right = sp.x;
    icon_btn(p, pal, Rect::new(right - 32.0, ty - 16.0, 32.0, 32.0), glyph::SPEAKER, St::Rest);
    right -= 32.0 + S2;
    if panel.w >= 520.0 {
        vline(p, pal.line, right, ty - 10.0, 20.0);
        right -= S2;
        if panel.w >= 700.0 {
            let r = btn_right(p, pal, right, ty, None, "Put back", Kind::Subtle, St::Off);
            right = r.x - S1;
        }
        let r = btn_right(p, pal, right, ty, Some(glyph::CUT), "Cut out", Kind::Secondary, St::Rest);
        right = r.x - S3;
        if panel.w >= 760.0 {
            p.text_right(Face::Ui, T_META, right, ty, &format!("{} marked", clock(MARKED.1 - MARKED.0)), pal.muted);
        }
    }

    // The lanes.
    let lane_x = panel.x + pad;
    let lane_w = panel.w - 2.0 * pad;
    let ruler_y = ty + 26.0;
    let frames = Rect::new(lane_x, ruler_y + 18.0, lane_w, if short { 40.0 } else { 56.0 });
    let sound = Rect::new(lane_x, frames.bottom() + 2.0, lane_w, if short { 0.0 } else { 30.0 });
    let lanes = Rect::new(lane_x, frames.y, lane_w, sound.bottom() - frames.y);
    let at = |t: f32| lane_x + lane_w * t / LENGTH;
    // Ruler: a tick every second, a label every five.
    let every = if lane_w > 700.0 { 5 } else { 10 };
    for s in 0..=(LENGTH as usize) {
        let x = at(s as f32).min(lanes.right() - 1.0);
        let major = s % every == 0;
        p.fill(Rect::new(x, ruler_y + if major { 6.0 } else { 10.0 }, 1.0, if major { 8.0 } else { 4.0 }), if major { pal.faint } else { pal.line });
        if major && s < 40 {
            p.text(Face::Ui, T_MICRO, x + 4.0, ruler_y + 6.0, &format!("0:{s:02}"), pal.muted, 40.0);
        }
    }
    // Frames: the recording's picture at each cell's own time.
    let old = p.clip(frames);
    let fw = frames.h * 16.0 / 9.0;
    let n = (frames.w / fw).ceil() as usize;
    for i in 0..n {
        let cell = Rect::new(frames.x + i as f32 * fw, frames.y, fw, frames.h);
        let c2 = p.clip(Rect::new(cell.x.max(frames.x), cell.y, (cell.w - 1.0).min(frames.right() - cell.x), cell.h));
        let o = p.offset(cell.x, cell.y);
        content::video_at(p, fw, frames.h, 0.35 + 0.4 * i as f32 / n as f32);
        p.restore_offset(o);
        p.restore(c2);
    }
    p.restore(old);
    // Sound.
    if !short {
        p.fill(sound, mix(ground, pal.text, 0.05));
        let mut b = PeakBuilder::new(64);
        let total = 48_000usize * 41 / 8;
        let mut samples = Vec::with_capacity(total);
        for i in 0..total {
            let t = i as f32 / total as f32;
            let swell = (t * 9.0).sin().abs() * 0.5 + (t * 37.0).sin().abs() * 0.3 + 0.12;
            let quiet = if (0.40..0.53).contains(&t) { 0.18 } else { 1.0 };
            let n = (((i as u32).wrapping_mul(2_654_435_761) >> 8) & 0xffff) as f32 / 32768.0 - 1.0;
            samples.push(n * swell * quiet * 0.9);
        }
        b.push(&samples);
        let peaks = b.finish();
        let view = 0..peaks.samples();
        let head = (peaks.samples() as f32 * HEAD / LENGTH) as u64;
        waveform::draw(p, pal, sound.inset(2.0), &peaks, view, Some(head));
    }
    // What is not kept: the trimmed ends and the cut piece, dimmed and hatched.
    for (a, b) in [(0.0, KEPT_FROM), (CUT.0, CUT.1), (KEPT_TO, LENGTH)] {
        let r = Rect::new(at(a), lanes.y, at(b) - at(a), lanes.h);
        p.fill_a(r, ground, 0.72);
        let mut hatch = Hatch::new(pal.muted);
        hatch.alpha = 0.5;
        hatch.pitch = 6.0;
        hatch.stroke = 1.0;
        p.hatch(r, 0.0, hatch);
    }
    // The piece marked for cutting: the accent's tint and its two brackets.
    let m = Rect::new(at(MARKED.0), lanes.y, at(MARKED.1) - at(MARKED.0), lanes.h);
    p.fill_a(m, pal.accent, 0.26);
    p.fill(Rect::new(m.x, m.y, 2.0, m.h), pal.accent);
    p.fill(Rect::new(m.right() - 2.0, m.y, 2.0, m.h), pal.accent);
    // The kept range's frame and its two handles.
    let kept = Rect::new(at(KEPT_FROM), lanes.y, at(KEPT_TO) - at(KEPT_FROM), lanes.h);
    p.fill(Rect::new(kept.x, kept.y - 2.0, kept.w, 2.0), pal.text);
    p.fill(Rect::new(kept.x, kept.bottom(), kept.w, 2.0), pal.text);
    for (x, left) in [(kept.x, true), (kept.right(), false)] {
        let h = Rect::new(if left { x - 10.0 } else { x }, kept.y - 2.0, 10.0, kept.h + 4.0);
        p.rbox(h, 3.0, pal.text);
        p.rbox(Rect::new(h.cx() - 1.0, h.cy() - 7.0, 2.0, 14.0), 1.0, ground);
    }
    // The playhead.
    let hx = at(HEAD);
    p.fill(Rect::new(hx - 1.0, ruler_y + 4.0, 2.0, lanes.bottom() - ruler_y + 2.0), RED);
    p.polygon(&[(hx - 6.0, ruler_y), (hx + 6.0, ruler_y), (hx + 6.0, ruler_y + 6.0), (hx, ruler_y + 12.0), (hx - 6.0, ruler_y + 6.0)], RED);

    // The summary.
    let sy = lanes.bottom() + 20.0;
    let kept_s = (KEPT_TO - KEPT_FROM) - (CUT.1 - CUT.0);
    let w = p.text(Face::Semibold, T_META, lane_x, sy, &format!("Keeps {} of {}", clock(kept_s), clock(LENGTH)), pal.text, 240.0);
    p.text(Face::Ui, T_META, lane_x + w + 10.0, sy, "1 piece cut", pal.muted, 120.0);
    if panel.w >= 560.0 {
        p.text_right(Face::Ui, T_META, lane_x + lane_w, sy, "MP4, cut at key frames · about 37 MB", pal.muted);
    }
}

fn base(p: &mut Painter, cx: &Cx, export_open: bool) -> Bar {
    let pal = cx.pal;
    shell::title(p, cx, Title::default());
    let left = if cx.w >= STRIP_FROM { STRIP_W } else { 0.0 };
    if left > 0.0 {
        shell::strip(p, cx, VIDEO, None);
    }
    let card = shell::card(p, cx, left);
    let bar = command_bar(p, cx, card, export_open);
    let stage = stage_rect(card);
    let panel_h = if cx.h >= 600.0 { PANEL_H } else { PANEL_SHORT };
    let panel = Rect::new(stage.x, stage.bottom() - panel_h, stage.w, panel_h);
    let area = Rect::new(stage.x, stage.y, stage.w, stage.h - panel_h);
    p.fill(area, super::ds::stage(pal));
    hline(p, pal.line, panel.x, panel.y, panel.w);
    // The picture, fitted with 24 round it.
    let a = ENTRIES[VIDEO].aspect();
    let (aw, ah) = (area.w - 2.0 * S6, area.h - 2.0 * S6);
    let (mut w, mut h) = (aw, aw / a);
    if h > ah {
        h = ah;
        w = h * a;
    }
    let pic = Rect::new((area.cx() - w / 2.0).round(), (area.cy() - h / 2.0).round(), w.round(), h.round());
    lift(p, pal, pic);
    cx.shots.draw(p, VIDEO, pic, 0.0);
    timeline(p, cx, panel);
    bar
}

pub fn trim(p: &mut Painter, cx: &Cx) {
    base(p, cx, false);
}

/// The Export button's menu open: what leaves, how the cuts are made, how large.
pub fn export(p: &mut Painter, cx: &Cx) {
    let pal = cx.pal;
    let bar = base(p, cx, true);
    let w = 336.0;
    let r = Rect::new(bar.export.right() - w, bar.export.bottom() + 6.0, w, 248.0);
    floating(p, pal, r, R_CARD);
    let x = r.x + S4;
    let iw = r.w - 2.0 * S4;
    let mut y = r.y + S4;
    p.text(Face::Semibold, T_STRONG, x, y + 9.0, "Export", pal.text, iw);
    y += 30.0;
    let labels = ["MP4", "Animated WebP", "Frame"];
    let sw = segments::bar_width(p, &labels);
    draw_selector(p, pal, Rect::new(x, y, sw.min(iw), SEGMENT_H), &labels, Some(0), None);
    y += SEGMENT_H + S4;
    let rows: [(&str, &str); 3] = [("Cuts", "At key frames (instant)"), ("Codec", "As recorded (H.264)"), ("Sound", "Kept")];
    for (i, (label, value)) in rows.iter().enumerate() {
        let cy = y + 14.0;
        p.text(Face::Ui, T_BODY, x, cy, label, if i == 1 { pal.faint } else { pal.text }, 80.0);
        let d = Dropdown::new([(0usize, *value)], 0);
        let dr = Rect::new(x + 88.0, cy - DROPDOWN_H / 2.0, iw - 88.0, DROPDOWN_H);
        draw_dropdown(p, pal, dr, &d, dropdown::Look { disabled: i == 1, ..Default::default() });
        y += 36.0;
    }
    hline(p, pal.popup_line, r.x + 1.0, y + 4.0, r.w - 2.0);
    let cy = r.bottom() - 28.0;
    p.text(Face::Semibold, T_BODY, x, cy - 8.0, "About 37 MB", pal.text, 160.0);
    p.text(Face::Ui, T_META, x, cy + 9.0, "31.4 s · 1920 × 1080", pal.muted, 180.0);
    btn_right(p, pal, r.right() - S4, cy, None, "Export", Kind::Primary, St::Rest);
}
