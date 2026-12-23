//! The timeline under a recording: the transport row, the ruler, the frames, the sound, what is
//! kept and cut, the playhead and the summary.
//!
//! [`timeline`] and [`transport`] work out the rectangles with no painter; drawing, hit tests and
//! the accessibility tree all read them. [`Timeline`] is all that [`draw`] knows, so a test can
//! draw a timeline without a window. Times are 100 ns units on the movie's timeline.

use super::{
    look::*,
    parts,
    trim::{Handle, Range},
};
use mdshared_text::bitmap::Bitmap;
use mdshared_ui::{
    controls::button::{self, Kind},
    gfx::{Face, Hatch, Painter, Rect, mix},
    glyph,
    waveform::{self, Peaks},
};

const SECOND: i64 = 10_000_000;

/// The frames' height, and in a low window.
pub(super) const FRAMES_H: f32 = 56.;
pub(super) const FRAMES_LOW: f32 = 40.;
const SOUND_H: f32 = 30.;
/// The width of a trim handle. It stands outside the kept range, its inner edge on the time.
const HANDLE_W: f32 = 10.;
/// How far beside a handle a press still takes it.
const HANDLE_REACH: f32 = 4.;
/// How much of what export leaves out, and of what it adds before a piece, is covered.
const OUT_ALPHA: f32 = 0.72;
const EXTRA_ALPHA: f32 = 0.4;

/// The panel's height: with the sound lane, without one (a recording with no sound), and in a
/// low window, which has none either.
pub(super) fn panel_h(short: bool, sound: bool) -> f32 {
    match (short, sound) {
        (true, _) => 152.,
        (false, true) => 196.,
        // The same without the sound and the 2 over it.
        (false, false) => 196. - SOUND_H - 2.,
    }
}

/// Where the timeline's parts are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Lanes {
    /// The transport row's middle line runs through it, from pad to pad.
    pub transport: Rect,
    pub ruler: Rect,
    pub frames: Rect,
    /// `None` where there is no sound lane.
    pub sound: Option<Rect>,
    pub summary: Rect,
    /// How long the recording is.
    pub length: i64,
}

/// Lays the lanes out on `panel` for a recording `length` long. A `short` panel, or one of a
/// recording without `sound`, has no sound lane.
pub(super) fn timeline(panel: Rect, length: i64, short: bool, sound: bool) -> Lanes {
    let pad = if panel.w < 560. { S3 } else { S6 };
    let (x, w) = (panel.x + pad, (panel.w - 2. * pad).max(0.));
    let at = |y: f32, h: f32| Rect::new(x, panel.y + y, w, h);
    let frames = at(72., if short { FRAMES_LOW } else { FRAMES_H });
    let sound = (sound && !short).then(|| Rect::new(x, frames.bottom() + 2., w, SOUND_H));
    let bottom = sound.map_or(frames.bottom(), |sound| sound.bottom());
    Lanes {
        transport: at(12., 32.),
        ruler: at(54., 18.),
        frames,
        sound,
        summary: Rect::new(x, bottom + 10., w, 20.),
        length: length.max(0),
    }
}

impl Lanes {
    /// The frames and the sound together.
    pub fn all(&self) -> Rect {
        let f = self.frames;
        let bottom = self.sound.map_or(f.bottom(), |sound| sound.bottom());
        Rect::new(f.x, f.y, f.w, bottom - f.y)
    }

    /// Where a time is.
    pub fn x_of(&self, t: i64) -> f32 {
        if self.length == 0 {
            return self.frames.x;
        }
        self.frames.x + (f64::from(self.frames.w) * t as f64 / self.length as f64) as f32
    }

    /// The time at a place, held to the recording.
    pub fn t_of(&self, x: f32) -> i64 {
        let share = f64::from(x - self.frames.x) / f64::from(self.frames.w.max(1.));
        ((share * self.length as f64).round() as i64).clamp(0, self.length)
    }

    /// From one time to another, over the lanes.
    pub fn span(&self, from: i64, to: i64) -> Rect {
        let (x, all) = (self.x_of(from), self.all());
        Rect::new(x, all.y, (self.x_of(to) - x).max(0.), all.h)
    }

    /// Where a handle of the kept range is drawn.
    pub fn handle(&self, handle: Handle, kept: Range) -> Rect {
        let all = self.all();
        let x = match handle {
            Handle::Start => self.x_of(kept.start) - HANDLE_W,
            Handle::End => self.x_of(kept.end),
        };
        Rect::new(x, all.y - 2., HANDLE_W, all.h + 4.)
    }

    /// The handle a press at a point takes. Where both are in reach it is the nearer one, so a
    /// range of one picture can still be opened to either side.
    pub fn handle_at(&self, x: f32, y: f32, kept: Range) -> Option<Handle> {
        let far = |handle: Handle| {
            let r = self.handle(handle, kept);
            let reach = r.inset(-HANDLE_REACH);
            reach.contains(x, y).then(|| (x - r.cx()).abs())
        };
        match (far(Handle::Start), far(Handle::End)) {
            (Some(start), Some(end)) if start <= end => Some(Handle::Start),
            (_, Some(_)) => Some(Handle::End),
            (Some(_), None) => Some(Handle::Start),
            (None, None) => None,
        }
    }

    /// Whether a press at a point moves the playhead: on the ruler or a lane.
    pub fn seeks(&self, x: f32, y: f32) -> bool {
        let (ruler, all) = (self.ruler, self.all());
        Rect::new(ruler.x, ruler.y, ruler.w, all.bottom() - ruler.y).contains(x, y)
    }

    /// The playhead: its line and its head on the ruler.
    fn playhead(&self, t: i64) -> (Rect, Rect) {
        let (x, all) = (self.x_of(t), self.all());
        let y = self.ruler.y;
        (
            Rect::new(x - 1., y + 4., 2., all.bottom() - y + 2.),
            Rect::new(x - 6., y, 12., 12.),
        )
    }
}

/// The widths of the transport row's words, measured once by the caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Words {
    pub cut: f32,
    pub restore: f32,
    /// One character of the clock: they are all as wide.
    pub digit: f32,
    /// The words beside a marked piece at their widest.
    pub marked: f32,
}

impl Default for Words {
    /// About what Segoe UI and Cascadia give; used until the first measure.
    fn default() -> Self {
        Self {
            cut: 92.,
            restore: 78.,
            digit: 8.,
            marked: 96.,
        }
    }
}

impl Words {
    pub fn measure(p: &mut Painter) -> Self {
        Self {
            cut: parts::button_w(p, Some(glyph::CUT), CUT, Kind::Secondary).ceil(),
            restore: parts::button_w(p, None, RESTORE, Kind::Subtle).ceil(),
            digit: p.measure(Face::Mono, T_BODY, "0"),
            marked: p.measure(Face::Ui, T_META, "00:00.0 marked").ceil(),
        }
    }
}

const CUT: &str = "Cut out";
const RESTORE: &str = "Put back";

/// Something the timeline can be asked for; most are buttons of the transport row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Previous,
    Play,
    Next,
    /// Cuts the marked piece out.
    Cut,
    /// Puts the cut piece under the playhead back.
    Restore,
    /// Marks where the piece to cut starts and ends. Only in the menu and on keys.
    MarkFrom,
    MarkTo,
}

/// Where the transport row's parts are. What a narrow row has no room for is `None`: the words
/// beside the marked piece go first, then Put back, then Cut out. Their keys stay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TransportRects {
    pub previous: Rect,
    pub play: Rect,
    pub next: Rect,
    pub time: Rect,
    pub marked: Option<Rect>,
    pub cut: Option<Rect>,
    pub restore: Option<Rect>,
}

/// Lays out the transport row of `lanes`.
pub(super) fn transport(lanes: &Lanes, words: Words) -> TransportRects {
    let row = lanes.transport;
    let icon = |x: f32| Rect::new(row.x + x, row.y, 32., 32.);
    // The time is as wide as the longest one, so nothing moves while it plays.
    let time_w = (words.digit * (2 * clock(lanes.length).len() + 3) as f32).ceil() + 2.;
    let time = Rect::new(row.x + 116., row.y, time_w, row.h);
    let mut right = row.right();
    let mut take = |w: f32, gap: f32| {
        let r = Rect::new(right - w, row.y, w, row.h);
        (r.x >= time.right() + S3).then(|| {
            right = r.x - gap;
            r
        })
    };
    let cut_first = lanes.transport.w - 116. - time_w < words.cut + words.restore + S1 + S3;
    let restore = if cut_first {
        None
    } else {
        take(words.restore, S1)
    };
    let cut = take(words.cut, S3);
    let marked = cut.and_then(|_| take(words.marked, 0.));
    TransportRects {
        previous: icon(0.),
        play: icon(36.),
        next: icon(72.),
        time,
        marked,
        cut,
        restore,
    }
}

impl TransportRects {
    /// The buttons there are, from left to right.
    pub fn controls(&self) -> Vec<(Control, Rect)> {
        let mut all = vec![
            (Control::Previous, self.previous),
            (Control::Play, self.play),
            (Control::Next, self.next),
        ];
        all.extend(self.cut.map(|r| (Control::Cut, r)));
        all.extend(self.restore.map(|r| (Control::Restore, r)));
        all
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Control> {
        self.controls()
            .into_iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(control, _)| control)
    }
}

/// What export writes for the trim as it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Written {
    /// Each piece from the key frame it starts at. Empty when nothing in the trim can be
    /// decoded.
    pub runs: Vec<(i64, i64)>,
    /// About how large the file is.
    pub bytes: u64,
}

impl Written {
    fn len(&self) -> i64 {
        self.runs.iter().map(|(a, b)| b - a).sum()
    }
}

/// Everything the timeline shows.
#[derive(Default)]
pub(super) struct Timeline<'a> {
    /// The playhead.
    pub head: i64,
    /// The pieces asked for, in order; never empty for a recording that is open.
    pub kept: &'a [Range],
    /// `None` until the recording is open.
    pub written: Option<&'a Written>,
    pub marks: (Option<i64>, Option<i64>),
    pub tiles: &'a [Option<Bitmap>],
    /// The sound, as the least and the most of each part of the recording's length.
    pub peaks: Option<&'a Peaks>,
    pub playing: bool,
    /// Nothing can be done yet: the recording is still opening.
    pub locked: bool,
    pub hot: Option<Control>,
    pub held: Option<Control>,
    /// What the keyboard is on.
    pub ring: Option<Control>,
    /// What to do next while a piece is being marked, in place of the fact about the result.
    pub hint: Option<&'a str>,
}

impl Timeline<'_> {
    /// The outer edges of what is kept.
    fn range(&self) -> Option<Range> {
        let (first, last) = (self.kept.first()?, self.kept.last()?);
        Some(Range {
            start: first.start,
            end: last.end,
        })
    }

    /// The marked piece.
    fn marked(&self) -> Option<Range> {
        match self.marks {
            (Some(start), Some(end)) if start < end => Some(Range { start, end }),
            _ => None,
        }
    }

    /// Whether the playhead is in a piece cut from the middle.
    pub fn in_cut(&self) -> bool {
        self.kept
            .windows(2)
            .any(|pair| (pair[0].end..pair[1].start).contains(&self.head))
    }

    pub fn enabled(&self, control: Control) -> bool {
        !self.locked && (control != Control::Restore || self.in_cut())
    }
}

/// A time as the transport shows it: `0:14.2`, `1:02:03.4`. Tenths are cut off, not rounded, so
/// it never shows a time that has not come.
pub(super) fn clock(t: i64) -> String {
    let tenths = t.max(0) / (SECOND / 10);
    let (s, tenth) = (tenths / 10, tenths % 10);
    if s < 3600 {
        format!("{}:{:02}.{tenth}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}.{tenth}", s / 3600, s / 60 % 60, s % 60)
    }
}

/// A size in the largest unit that leaves a whole number to read: `820 KB`, `48.2 MB`, `1.4 GB`.
pub(super) fn size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    let mut value = bytes as f64 / 1024.;
    let mut unit = 0;
    while value >= 1000. && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    if unit == 0 || value >= 100. {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The same for a size that is only worked out: no more figures than it can be trusted to.
fn about(bytes: u64) -> String {
    let words = size(bytes);
    match words.split_once('.') {
        Some((whole, rest)) if whole.len() > 1 => {
            let unit = rest.split_once(' ').map_or("", |(_, unit)| unit);
            let up = u64::from(rest.as_bytes()[0] >= b'5');
            let whole = whole.parse::<u64>().unwrap_or(0) + up;
            format!("about {whole} {unit}")
        }
        _ => format!("about {words}"),
    }
}

/// The summary's two parts at its left: how much is kept, and how many pieces are cut.
pub(super) fn kept_words(kept: &[Range], length: i64) -> (String, String) {
    let total: i64 = kept.iter().map(|r| r.len()).sum();
    let all = total == length;
    let keeps = if all {
        format!("Keeps all of {}", clock(length))
    } else {
        format!("Keeps {} of {}", clock(total), clock(length))
    };
    let cuts = match kept.len().saturating_sub(1) {
        0 => String::new(),
        1 => "1 piece cut".into(),
        n => format!("{n} pieces cut"),
    };
    (keeps, cuts)
}

/// What the file will be, at the summary's right: the longest of these that fits is shown. A
/// piece starts at the key frame before it, so the file can be longer than what is kept; then
/// how long it is stays in every form.
pub(super) fn result_words(kept: &[Range], length: i64, written: &Written) -> Vec<String> {
    let total: i64 = kept.iter().map(|r| r.len()).sum();
    if total == length {
        return vec![
            "Drag the ends to trim · Shift+I and Shift+O mark a piece to cut".into(),
            "Drag the ends to trim".into(),
        ];
    }
    if written.runs.is_empty() {
        return vec![
            "Nothing in this range can be played".into(),
            "Nothing to export".into(),
        ];
    }
    let about = about(written.bytes);
    let exports = clock(written.len());
    if exports == clock(total) {
        return vec![format!("Cuts land on key frames · {about}"), about];
    }
    vec![
        format!("Cuts land on key frames: exports {exports} · {about}"),
        format!("Exports {exports} · {about}"),
        format!("Exports {exports}"),
    ]
}

/// The ruler's steps for `w` pixels of `length`: from one label to the next, and from one tick
/// to the next. Labels are at least 80 apart.
fn ruler_steps(length: i64, w: f32) -> (i64, i64) {
    const STEPS: [(i64, i64); 16] = [
        (SECOND / 10, SECOND / 50),
        (SECOND / 5, SECOND / 20),
        (SECOND / 2, SECOND / 10),
        (SECOND, SECOND / 5),
        (2 * SECOND, SECOND / 2),
        (5 * SECOND, SECOND),
        (10 * SECOND, SECOND),
        (15 * SECOND, 5 * SECOND),
        (30 * SECOND, 5 * SECOND),
        (60 * SECOND, 10 * SECOND),
        (120 * SECOND, 30 * SECOND),
        (300 * SECOND, 60 * SECOND),
        (600 * SECOND, 60 * SECOND),
        (1800 * SECOND, 300 * SECOND),
        (3600 * SECOND, 600 * SECOND),
        (14400 * SECOND, 3600 * SECOND),
    ];
    let per_pixel = length as f64 / f64::from(w.max(1.));
    STEPS
        .into_iter()
        .find(|(label, _)| *label as f64 >= 80. * per_pixel)
        .unwrap_or_else(|| {
            // A day and more: whole hours, as many as it takes.
            let hour = 3600 * SECOND;
            let label = ((80. * per_pixel / hour as f64).ceil() as i64).max(1) * hour;
            (label, label)
        })
}

/// A label of the ruler: whole seconds, with tenths only where the labels need them.
fn ruler_label(t: i64, step: i64) -> String {
    if step < SECOND {
        clock(t)
    } else {
        parts::length((t / (SECOND / 1000)) as u64)
    }
}

/// Draws the timeline on the card.
pub(super) fn draw(
    p: &mut Painter,
    look: &Look,
    lanes: &Lanes,
    at: &TransportRects,
    t: &Timeline<'_>,
) {
    draw_transport(p, look, lanes, at, t);
    if lanes.length == 0 || lanes.frames.w <= 0. {
        return;
    }
    draw_ruler(p, look, lanes);
    draw_frames(p, look, lanes, t.tiles);
    if let Some(r) = lanes.sound {
        draw_sound(p, look, lanes, r, t);
    }
    if t.locked {
        return;
    }
    draw_left_out(p, look, lanes, t);
    draw_marks(p, look, lanes, t.marks);
    if let Some(range) = t.range() {
        draw_kept(p, look, lanes, range);
    }
    let (line, head) = lanes.playhead(t.head);
    p.fill(line, RED);
    let point = [
        (head.x, head.y),
        (head.right(), head.y),
        (head.right(), head.cy()),
        (head.cx(), head.bottom()),
        (head.x, head.cy()),
    ];
    p.polygon(&point, RED);
    draw_summary(p, look, lanes, t);
}

fn draw_transport(
    p: &mut Painter,
    look: &Look,
    lanes: &Lanes,
    at: &TransportRects,
    t: &Timeline<'_>,
) {
    let pal = &look.pal;
    let state = |control: Control| button::Look {
        hovered: t.hot == Some(control),
        pressed: t.held == Some(control),
        focused: t.ring == Some(control),
        disabled: !t.enabled(control),
        high_contrast: look.high_contrast,
        ..Default::default()
    };
    parts::icon_btn(p, look, at.previous, glyph::BACK, state(Control::Previous));
    parts::icon_btn(p, look, at.next, glyph::FORWARD, state(Control::Next));
    // Play is a disc in the text colour: the accent is Export's.
    let (r, on) = (at.play, state(Control::Play));
    let disc = match (on.disabled, on.hovered) {
        (true, _) => pal.faint,
        (_, true) => mix(pal.text, look.card(), if on.pressed { 0.28 } else { 0.16 }),
        _ => pal.text,
    };
    parts::dot(p, r.cx(), r.cy(), 16., disc);
    let (icon, dx) = if t.playing {
        (glyph::PAUSE, 0.)
    } else {
        (glyph::PLAY, 1.)
    };
    p.icon(icon, 14., r.cx() + dx, r.cy(), look.card());
    if on.focused {
        mdshared_ui::focus::draw_ring(p, pal, r, r.w / 2.);
    }

    let (x, cy) = (at.time.x, at.time.cy());
    let now = clock(if t.locked { 0 } else { t.head });
    let w = p.text(Face::Mono, T_BODY, x, cy, &now, pal.text, at.time.w);
    let total = format!(" / {}", clock(lanes.length));
    let room = (at.time.w - w).max(0.) + 2.;
    p.text(Face::Mono, T_BODY, x + w, cy, &total, pal.muted, room);

    if let Some(r) = at.cut {
        let look = state(Control::Cut);
        button::draw_with_icon(p, pal, r, Some(glyph::CUT), CUT, Kind::Secondary, look);
    }
    if let Some(r) = at.restore {
        button::draw(p, pal, r, RESTORE, Kind::Subtle, state(Control::Restore));
    }
    if let (Some(r), Some(piece)) = (at.marked, t.marked().filter(|_| !t.locked)) {
        let words = format!("{} marked", clock(piece.len()));
        p.text_right(Face::Ui, T_META, r.right(), r.cy(), &words, pal.muted);
    }
}

fn draw_ruler(p: &mut Painter, look: &Look, lanes: &Lanes) {
    let pal = &look.pal;
    let r = lanes.ruler;
    let (label, tick) = ruler_steps(lanes.length, r.w);
    let mut t = 0;
    while t <= lanes.length {
        let x = lanes.x_of(t).min(r.right() - 1.);
        if t % label == 0 {
            p.fill(Rect::new(x, r.y + 6., 1., 8.), pal.faint);
            let words = ruler_label(t, label);
            let w = p.measure(Face::Ui, T_MICRO, &words);
            // Clear of the playhead's head when it stands on the tick, as it does at the start.
            if x + S2 + w <= r.right() {
                p.text(
                    Face::Ui,
                    T_MICRO,
                    x + S2,
                    r.y + 6.,
                    &words,
                    pal.muted,
                    w + 2.,
                );
            }
        } else {
            p.fill(Rect::new(x, r.y + 10., 1., 4.), pal.line);
        }
        t += tick;
    }
}

fn draw_frames(p: &mut Painter, look: &Look, lanes: &Lanes, tiles: &[Option<Bitmap>]) {
    let r = lanes.frames;
    let blank = mix(look.card(), look.pal.text, 0.07);
    if tiles.is_empty() {
        p.fill(r, blank);
        return;
    }
    let old = p.clip(r);
    let w = r.w / tiles.len() as f32;
    for (i, tile) in tiles.iter().enumerate() {
        // A line of the card's colour parts a cell from the next.
        let last = i + 1 == tiles.len();
        let cell = Rect::new(r.x + i as f32 * w, r.y, w - if last { 0. } else { 1. }, r.h);
        let Some(picture) = tile else {
            p.fill(cell, blank);
            continue;
        };
        let (x, y, right, bottom) = p.dev_rect(cell);
        let (pw, ph) = (picture.width as i32, picture.height as i32);
        let inner = p.clip(cell);
        if pw < right - x || ph < bottom - y {
            p.fill(cell, blank);
        }
        let (dx, dy) = (x + (right - x - pw) / 2, y + (bottom - y - ph) / 2);
        p.blit(picture, 0, ph, dx, dy);
        p.restore(inner);
    }
    p.restore(old);
}

fn draw_sound(p: &mut Painter, look: &Look, lanes: &Lanes, r: Rect, t: &Timeline<'_>) {
    let pal = &look.pal;
    p.fill(r, mix(look.card(), pal.text, 0.05));
    let Some(peaks) = t.peaks else { return };
    let all = peaks.samples();
    let head = (all as f64 * t.head as f64 / lanes.length as f64) as u64;
    let inner = Rect::new(r.x, r.y + 2., r.w, r.h - 4.);
    waveform::draw(p, pal, inner, peaks, 0..all, Some(head));
}

/// Covers what the file will not have, and lightly what it will have though it was cut: the
/// pictures from a key frame to where a piece was asked to start.
fn draw_left_out(p: &mut Painter, look: &Look, lanes: &Lanes, t: &Timeline<'_>) {
    let ground = look.card();
    let runs: Vec<(i64, i64)> = match t.written {
        Some(written) => written.runs.clone(),
        None => t.kept.iter().map(|r| (r.start, r.end)).collect(),
    };
    for (from, to) in gaps(&runs, lanes.length) {
        let r = lanes.span(from, to);
        p.fill_a(r, ground, OUT_ALPHA);
        let mut hatch = Hatch::new(look.pal.muted);
        hatch.alpha = 0.5;
        hatch.pitch = 6.;
        hatch.stroke = 1.;
        p.hatch(r, 0., hatch);
    }
    for (from, to) in extras(&runs, t.kept) {
        p.fill_a(lanes.span(from, to), ground, EXTRA_ALPHA);
    }
}

/// What lies outside `runs`, which are in order, from 0 to `length`.
fn gaps(runs: &[(i64, i64)], length: i64) -> Vec<(i64, i64)> {
    let mut from = 0;
    let mut all = Vec::new();
    for &(start, end) in runs {
        if start > from {
            all.push((from, start));
        }
        from = from.max(end);
    }
    if from < length {
        all.push((from, length));
    }
    all
}

/// What `runs` have that `kept` does not: written, though it was not asked for.
fn extras(runs: &[(i64, i64)], kept: &[Range]) -> Vec<(i64, i64)> {
    let mut all = Vec::new();
    for &(start, end) in runs {
        let inside: Vec<(i64, i64)> = kept
            .iter()
            .filter(|r| r.end > start && r.start < end)
            .map(|r| (r.start.max(start) - start, r.end.min(end) - start))
            .collect();
        let missed = gaps(&inside, end - start).into_iter();
        all.extend(missed.map(|(a, b)| (a + start, b + start)));
    }
    all
}

fn draw_marks(p: &mut Painter, look: &Look, lanes: &Lanes, marks: (Option<i64>, Option<i64>)) {
    let accent = look.pal.accent;
    let all = lanes.all();
    if let (Some(from), Some(to)) = marks
        && from < to
    {
        p.fill_a(lanes.span(from, to), accent, 0.26);
    }
    // A bracket at each mark, open towards the piece, so that one alone says which it is.
    for (mark, end) in [(marks.0, false), (marks.1, true)] {
        let Some(t) = mark else { continue };
        let x = lanes.x_of(t) - if end { 2. } else { 0. };
        p.fill(Rect::new(x, all.y, 2., all.h), accent);
        if marks.0.is_none() || marks.1.is_none() {
            let x = if end { x - 6. } else { x };
            p.fill(Rect::new(x, all.y, 8., 2.), accent);
            p.fill(Rect::new(x, all.bottom() - 2., 8., 2.), accent);
        }
    }
}

fn draw_kept(p: &mut Painter, look: &Look, lanes: &Lanes, range: Range) {
    let ink = look.pal.text;
    let kept = lanes.span(range.start, range.end);
    p.fill(Rect::new(kept.x, kept.y - 2., kept.w, 2.), ink);
    p.fill(Rect::new(kept.x, kept.bottom(), kept.w, 2.), ink);
    for handle in [Handle::Start, Handle::End] {
        let r = lanes.handle(handle, range);
        p.rbox(r, 3., ink);
        let grip = Rect::new(r.cx() - 1., r.cy() - 7., 2., 14.);
        p.rbox(grip, 1., look.card());
    }
}

/// The summary in one line, for a screen reader.
pub(super) fn summary_words(t: &Timeline<'_>, length: i64) -> String {
    let (keeps, cuts) = kept_words(t.kept, length);
    let result = match (t.hint, t.written) {
        (Some(hint), _) => hint.to_owned(),
        (None, Some(written)) => result_words(t.kept, length, written).remove(0),
        (None, None) => String::new(),
    };
    let marked = t
        .marked()
        .map(|piece| format!("{} marked", clock(piece.len())));
    [Some(keeps), Some(cuts), marked, Some(result)]
        .into_iter()
        .flatten()
        .filter(|words| !words.is_empty())
        .collect::<Vec<_>>()
        .join(". ")
}

fn draw_summary(p: &mut Painter, look: &Look, lanes: &Lanes, t: &Timeline<'_>) {
    let pal = &look.pal;
    let r = lanes.summary;
    let (keeps, cuts) = kept_words(t.kept, lanes.length);
    let mut x = r.x + p.text(Face::Semibold, T_META, r.x, r.cy(), &keeps, pal.text, r.w);
    if !cuts.is_empty() {
        let room = (r.right() - x - 10.).max(0.);
        x += 10. + p.text(Face::Ui, T_META, x + 10., r.cy(), &cuts, pal.muted, room);
    }
    let room = r.right() - x - S6;
    let (words, ink) = match (t.hint, t.written) {
        (Some(hint), _) => (vec![hint.to_owned()], pal.text),
        (None, Some(written)) => (result_words(t.kept, lanes.length, written), pal.muted),
        (None, None) => return,
    };
    let fits = words
        .iter()
        .find(|words| p.measure(Face::Ui, T_META, words) <= room);
    if let Some(words) = fits {
        p.text_right(Face::Ui, T_META, r.right(), r.cy(), words, ink);
    } else if t.hint.is_some() {
        // A hint is cut short rather than not said.
        p.text(
            Face::Ui,
            T_META,
            x + S6,
            r.cy(),
            &words[0],
            ink,
            room.max(0.),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LENGTH: i64 = 41 * SECOND;
    const PANELS: [f32; 5] = [559., 639., 720., 991., 1591.];

    fn range(start: f64, end: f64) -> Range {
        let at = |s: f64| (s * SECOND as f64) as i64;
        Range {
            start: at(start),
            end: at(end),
        }
    }

    fn lanes(w: f32, short: bool) -> Lanes {
        let h = panel_h(short, true);
        timeline(Rect::new(129., 544., w, h), LENGTH, short, true)
    }

    #[test]
    fn a_place_and_its_time_are_the_same_within_a_pixel() {
        for w in PANELS {
            for length in [SECOND / 30, LENGTH, 3 * 3600 * SECOND] {
                let lanes = timeline(Rect::new(129., 544., w, 196.), length, false, true);
                let pixel = length as f64 / f64::from(lanes.frames.w);
                for i in 0..=100 {
                    let t = length * i / 100;
                    let back = lanes.t_of(lanes.x_of(t));
                    assert!((back - t).abs() as f64 <= pixel, "{w} {length}: {t} {back}");
                }
                assert_eq!(lanes.x_of(0), lanes.frames.x);
                assert_eq!(lanes.t_of(-50.), 0);
                assert_eq!(lanes.t_of(9999.), length);
            }
        }
        // A recording with no length has one place and one time.
        let none = timeline(Rect::new(0., 0., 600., 196.), 0, false, true);
        assert_eq!((none.x_of(5), none.t_of(300.)), (none.frames.x, 0));
    }

    #[test]
    fn the_lanes_follow_each_other_down_the_panel_and_a_low_window_has_no_sound() {
        assert_eq!(panel_h(false, true), 196.);
        assert_eq!(panel_h(true, true), 152.);
        assert_eq!(panel_h(false, false), 164.);
        for w in PANELS {
            for (short, sound) in [(false, true), (true, true), (false, false), (true, false)] {
                let panel = Rect::new(129., 544., w, panel_h(short, sound));
                let l = timeline(panel, LENGTH, short, sound);
                assert_eq!(l.sound.is_some(), sound && !short);
                let mut y = panel.y;
                let down = [Some(l.transport), Some(l.ruler), Some(l.frames), l.sound];
                for r in down.into_iter().flatten().chain([l.summary]) {
                    assert!(r.y >= y && r.x > panel.x && r.right() < panel.right());
                    y = r.bottom();
                }
                assert!(y <= panel.bottom());
                // A handle at either end of the recording stays on the panel.
                let kept = range(0., 41.);
                assert!(l.handle(Handle::Start, kept).x >= panel.x);
                assert!(l.handle(Handle::End, kept).right() <= panel.right());
            }
        }
    }

    #[test]
    fn a_handle_is_taken_where_it_is_drawn_and_a_tight_range_still_opens_to_both_sides() {
        let l = lanes(991., false);
        for kept in [range(2.6, 37.8), range(0., 41.), range(9., 9.02)] {
            for handle in [Handle::Start, Handle::End] {
                let r = l.handle(handle, kept);
                for (x, y) in [
                    (r.cx(), r.cy()),
                    (r.cx(), r.y + 1.),
                    (r.cx(), r.bottom() - 1.),
                ] {
                    assert_eq!(l.handle_at(x, y, kept), Some(handle), "{kept:?}");
                }
            }
        }
        let kept = range(2.6, 37.8);
        let end = l.handle(Handle::End, kept);
        // The inner edge is the time, and the lane beside it is the playhead's.
        assert_eq!(end.x, l.x_of(kept.end));
        assert_eq!(l.handle_at(end.x - 8., end.cy(), kept), None);
        assert!(l.seeks(end.x - 8., end.cy()) && l.seeks(l.x_of(SECOND), l.ruler.cy()));
        assert!(!l.seeks(end.x, l.summary.cy()) && !l.seeks(end.x, l.transport.cy()));
    }

    #[test]
    fn the_transport_rows_parts_never_touch_and_leave_from_the_words_inward() {
        let words = Words::default();
        let mut had = [false; 3];
        for w in [300., 400., 480., 559., 639., 720., 991., 1591.] {
            for length in [LENGTH, 5 * 3600 * SECOND] {
                let panel = Rect::new(0., 0., w, 196.);
                let l = timeline(panel, length, false, true);
                let at = transport(&l, words);
                let mut all: Vec<Rect> = at.controls().into_iter().map(|(_, r)| r).collect();
                all.insert(3, at.time);
                all.extend(at.marked);
                all.sort_by(|a, b| a.x.total_cmp(&b.x));
                for pair in all.windows(2) {
                    assert!(pair[0].right() <= pair[1].x, "{w}: {pair:?}");
                }
                for (control, r) in at.controls() {
                    assert_eq!(at.hit(r.cx(), r.cy()), Some(control));
                }
                assert!(w < 559. || all.last().unwrap().right() <= w);
                let has = [at.cut, at.restore, at.marked].map(|r| r.is_some());
                // Put back goes before Cut out, and the words before both.
                assert!(has[0] || !has[1]);
                assert!(has[1] || !has[2]);
                if length == LENGTH {
                    assert!((0..3).all(|i| has[i] || !had[i]), "wider has no less");
                    had = has;
                    assert!(w < 559. || (has[0] && has[1]), "both at the least width");
                }
            }
        }
        assert_eq!(had, [true; 3]);
    }

    #[test]
    fn put_back_is_there_to_press_only_in_a_cut_piece() {
        let kept = [range(2., 10.), range(15., 30.)];
        let at = |s: i64| Timeline {
            head: s * SECOND,
            kept: &kept,
            ..Default::default()
        };
        assert!(at(12).enabled(Control::Restore));
        for s in [0, 5, 15, 35] {
            assert!(!at(s).enabled(Control::Restore), "{s}");
            assert!(at(s).enabled(Control::Cut));
        }
        let locked = Timeline {
            locked: true,
            ..at(12)
        };
        assert!(!locked.enabled(Control::Play) && !locked.enabled(Control::Restore));
    }

    #[test]
    fn times_are_minutes_with_tenths_and_sizes_have_three_figures() {
        assert_eq!(clock(0), "0:00.0");
        assert_eq!(clock(14 * SECOND + 2_999_999), "0:14.2");
        assert_eq!(clock(3723 * SECOND + 4_000_000), "1:02:03.4");
        assert_eq!(size(0), "0 KB");
        assert_eq!(size(840_000), "820 KB");
        assert_eq!(size(50_541_363), "48.2 MB");
        assert_eq!(size(1_503_238_553), "1.4 GB");
        assert_eq!(size(1_040_000_000), "992 MB");
        assert_eq!(about(1_503_238_553), "about 1.4 GB");
        assert_eq!(about(50_541_363), "about 48 MB");
        assert_eq!(about(99_800_000), "about 95 MB");
        assert_eq!(about(840_000), "about 820 KB");
    }

    #[test]
    fn the_summary_says_what_is_kept_and_what_the_file_will_be() {
        let kept = [range(2.6, 17.5), range(21.3, 37.8)];
        let (keeps, cuts) = kept_words(&kept, LENGTH);
        assert_eq!(
            (keeps.as_str(), cuts.as_str()),
            ("Keeps 0:31.4 of 0:41.0", "1 piece cut")
        );
        let written = |runs: &[Range]| Written {
            runs: runs.iter().map(|r| (r.start, r.end)).collect(),
            bytes: 38_797_312,
        };
        let exact = result_words(&kept, LENGTH, &written(&kept));
        assert_eq!(exact[0], "Cuts land on key frames · about 37 MB");
        // The first piece starts 0.6 s earlier, at its key frame: every form says so.
        let early = [range(2., 17.5), range(21.3, 37.8)];
        let early = result_words(&kept, LENGTH, &written(&early));
        assert!(
            early.iter().all(|words| words.contains("xports 0:32.0")),
            "{early:?}"
        );
        let whole = [range(0., 41.)];
        assert_eq!(
            kept_words(&whole, LENGTH),
            ("Keeps all of 0:41.0".into(), String::new())
        );
        assert!(result_words(&whole, LENGTH, &written(&whole))[0].starts_with("Drag the ends"));
        let none = result_words(&kept, LENGTH, &Written::default());
        assert!(none[0].contains("can be played"));
    }

    #[test]
    fn what_is_left_out_and_what_is_added_cover_the_rest_of_the_recording() {
        assert_eq!(gaps(&[(2, 5), (7, 9)], 10), [(0, 2), (5, 7), (9, 10)]);
        assert_eq!(gaps(&[(0, 10)], 10), []);
        assert_eq!(gaps(&[], 10), [(0, 10)]);
        let kept = [Range { start: 3, end: 5 }, Range { start: 8, end: 9 }];
        assert_eq!(extras(&[(2, 5), (7, 9)], &kept), [(2, 3), (7, 8)]);
        // A cut shorter than its key frames are apart is not cut at all: it is all extra.
        assert_eq!(extras(&[(2, 9)], &kept), [(2, 3), (5, 8)]);
        assert_eq!(extras(&[(3, 5), (8, 9)], &kept), []);
    }

    #[test]
    fn the_rulers_labels_keep_their_distance_at_any_length() {
        for w in [500., 591., 943., 1543.] {
            for s in [1, 3, 10, 41, 600, 7200, 200_000] {
                let (label, tick) = ruler_steps(s * SECOND, w);
                let pixels = f64::from(w) * label as f64 / (s * SECOND) as f64;
                assert!(pixels >= 79.9 && label % tick == 0, "{w} {s}: {pixels}");
                assert!((s * SECOND) / tick <= 1000);
            }
        }
        assert_eq!(ruler_steps(LENGTH, 943.), (5 * SECOND, SECOND));
        assert_eq!(ruler_steps(LENGTH, 591.), (10 * SECOND, SECOND));
        assert_eq!(ruler_label(65 * SECOND, 5 * SECOND), "1:05");
        assert_eq!(ruler_label(SECOND / 2, SECOND / 2), "0:00.5");
    }
}
