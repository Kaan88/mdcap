//! The strip: the left column over a capture. The Library row, then every capture, newest first,
//! each a thumbnail of its own height, with the day's name where the day changes.
//!
//! [`strip_rows`] places them from their shapes and days, with no painter; [`Strip`] keeps the
//! answer until the library changes, and scrolling, hit tests and drawing read it.

use super::{
    CaptureId,
    bar::{self, About},
    grid,
    library::History,
    look::*,
    parts,
    shell::{self, BAR_H},
};
use mdcap_library::HistoryEntry;
use mdcap_model::{
    grid::days::{self, Date},
    journal::CaptureKind,
};
use mdshared_ui::{
    anim::Animator,
    focus,
    gfx::{Face, Painter, Rect},
    picture::Picture,
    scroll::{SmoothScroll, draw_scrollbar_animated, offset_for_thumb, scrollbar},
};
use std::{collections::HashMap, ops::Range};

/// A thumbnail's least and greatest height.
const THUMB_H: (f32, f32) = (44., 104.);
/// The band a day's name stands in, its middle [`S3`] down.
const LABEL_H: f32 = S6;
/// The scroll offset's and the scrollbar's names in the window's animator.
const SCROLL: &str = "strip-scroll";
const BAR: &str = "strip-bar";

/// What the strip has under a point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    /// The Library row.
    Library,
    Capture(CaptureId),
}

/// A capture's place in the strip, from the top of what scrolls.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    /// The day's name in the band over the thumbnail.
    pub label: Option<String>,
    pub y: f32,
    pub h: f32,
}

/// Places captures of these shapes (width over height) and days, newest first, in a column
/// `w` wide. Returns them with the height of it all.
pub(super) fn strip_rows(captures: &[(f32, Date)], w: f32, today: Date) -> (Vec<Row>, f32) {
    let mut rows = Vec::with_capacity(captures.len());
    let mut y = 0.;
    for group in days::groups(captures.iter().map(|(_, date)| *date), today) {
        let mut label = Some(group.name);
        y += LABEL_H;
        for (shape, _) in &captures[group.range] {
            let h = (w / shape.max(0.01)).clamp(THUMB_H.0, THUMB_H.1).round();
            let label = label.take();
            rows.push(Row { label, y, h });
            y += h + S3;
        }
    }
    (rows, y)
}

/// A capture's shape as it is shown: the selection's, or the whole picture's without one.
fn shape(entry: &HistoryEntry) -> f32 {
    let (w, h) = size(entry);
    if w == 0 || h == 0 {
        1.6
    } else {
        w as f32 / h as f32
    }
}

/// The size of a capture's picture before its annotations: what was selected of it, which the
/// journal keeps beside the size of the whole.
pub(super) fn size(entry: &HistoryEntry) -> (u32, u32) {
    let capture = &entry.capture;
    let used = capture.extras.used.iter().rev();
    let selection = used
        .filter_map(|field| field.strip_prefix("selection="))
        .find_map(|value| {
            let mut sides = value.split(',').skip(2).map(|side| side.trim().parse());
            let (Some(Ok(w)), Some(Ok(h))) = (sides.next(), sides.next()) else {
                return None;
            };
            (w > 0 && h > 0).then_some((w, h))
        });
    selection.unwrap_or((capture.width, capture.height))
}

/// Where the thumbnails scroll: under the command bar's line, to the window's bottom.
fn pane(left: Rect) -> Rect {
    let y = left.y + BAR_H + 1.;
    Rect::new(left.x, y, left.w, (left.bottom() - y).max(0.))
}

/// The strip's places and where it is scrolled to.
#[derive(Default)]
pub(super) struct Strip {
    /// The snapshot and the day the rows were made for.
    of: Option<(u64, Date)>,
    rows: Vec<Row>,
    height: f32,
    scroll: SmoothScroll,
    /// The offset the last frame drew: what a point is on.
    offset: f32,
    /// Thumbnails cut to their places.
    cut: HashMap<CaptureId, Picture>,
    /// The pointer is over the strip, so its scrollbar shows.
    over: bool,
    /// The scrollbar's thumb is held, this far under its top.
    held: Option<f32>,
}

impl Strip {
    /// Brings the rows in line with the library.
    pub fn follow(&mut self, history: &History, today: Date) {
        let of = Some((history.revision, today));
        if self.of == of {
            return;
        }
        self.of = of;
        let captures: Vec<_> = history
            .entries
            .iter()
            .map(|entry| (shape(entry), bar::date(entry.capture.time_ms).0))
            .collect();
        (self.rows, self.height) = strip_rows(&captures, shell::STRIP_W - 2. * S3, today);
        self.new_pictures();
    }

    /// Some thumbnails were made anew: they are cut again when they are drawn.
    pub fn new_pictures(&mut self) {
        self.cut.clear();
    }

    /// The thumbnail in place `index` where it is scrolled to.
    fn thumb(&self, left: Rect, index: usize) -> Option<Rect> {
        let row = self.rows.get(index)?;
        let y = pane(left).y + row.y - self.offset;
        Some(Rect::new(left.x + S3, y, left.w - 2. * S3, row.h))
    }

    /// The captures in view, and the next one.
    pub fn range(&self, left: Rect) -> Range<usize> {
        let (top, view) = (self.offset, pane(left).h);
        let from = self.rows.partition_point(|row| row.y + row.h < top);
        let past = self.rows.partition_point(|row| row.y < top + view);
        from..(past + 1).min(self.rows.len()).max(from)
    }

    /// Turns the wheel: `dy` is positive when the content moves down. Whether it moved.
    pub fn wheel(&mut self, left: Rect, dy: f32) -> bool {
        self.scroll.scroll_by(-dy, self.height, pane(left).h)
    }

    /// Scrolls as little as shows the capture in place `index` with its day's name.
    pub fn reveal(&mut self, left: Rect, index: usize) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let view = pane(left).h;
        let (low, high) = (row.y - LABEL_H, row.y + row.h + S3);
        let to = self.scroll.target().min(low).max(high - view).min(low);
        self.scroll.scroll_to(to, self.height, view);
    }

    fn scrollbar(&self, left: Rect) -> Option<(Rect, Rect)> {
        let pane = pane(left);
        scrollbar(pane, self.height, pane.h, self.offset)
    }

    /// The pointer moved or left. Whether the strip's look changed.
    pub fn pointer(&mut self, left: Rect, at: Option<(f32, f32)>) -> bool {
        if let (Some(under), Some((_, y))) = (self.held, at) {
            self.drag_bar(left, y - under);
            return true;
        }
        let over = at.is_some_and(|(x, y)| left.contains(x, y));
        std::mem::replace(&mut self.over, over) != over
    }

    /// A press at a point. Whether it was the scrollbar's.
    pub fn press_bar(&mut self, left: Rect, x: f32, y: f32) -> bool {
        let Some((track, thumb)) = self.scrollbar(left) else {
            return false;
        };
        if !track.contains(x, y) {
            return false;
        }
        // A press beside the thumb brings its middle under the pointer.
        let under = if (thumb.y..thumb.bottom()).contains(&y) {
            y - thumb.y
        } else {
            thumb.h / 2.
        };
        self.held = Some(under);
        self.drag_bar(left, y - under);
        true
    }

    fn drag_bar(&mut self, left: Rect, y: f32) {
        if let Some((track, thumb)) = self.scrollbar(left) {
            let view = pane(left).h;
            let to = offset_for_thumb(track, thumb.h, y, self.height, view);
            self.scroll.jump_to(to, self.height, view);
        }
    }

    /// The press ended. Whether it held the scrollbar.
    pub fn release(&mut self) -> bool {
        self.held.take().is_some()
    }

    /// What the strip has at a point.
    pub fn hit(&self, history: &History, left: Rect, x: f32, y: f32) -> Option<Hit> {
        if shell::library_row(left).contains(x, y) {
            return Some(Hit::Library);
        }
        if !pane(left).contains(x, y) {
            return None;
        }
        self.range(left)
            .find(|index| {
                // Half the gap round a thumbnail is still its own.
                self.thumb(left, *index)
                    .is_some_and(|r| r.inset(-S3 / 2.).contains(x, y))
            })
            .and_then(|index| history.entries.get(index))
            .map(|entry| Hit::Capture(entry.capture.id))
    }

    /// Where a capture's thumbnail is, while any of it is in view.
    pub fn place(&self, history: &History, left: Rect, id: CaptureId) -> Option<Rect> {
        let index = self.range(left).find(|index| {
            let entry = history.entries.get(*index);
            entry.is_some_and(|entry| entry.capture.id == id)
        })?;
        self.thumb(left, index)
    }

    /// Moves the scrolling on to this frame.
    pub fn frame(&mut self, anim: &mut Animator, left: Rect, px: f32) {
        let offset = self.scroll.offset(anim, SCROLL, self.height, pane(left).h);
        self.offset = (offset / px).round() * px;
    }

    /// Draws the strip over the chrome. `focus` is what the keyboard is visibly on.
    pub fn draw(
        &mut self,
        p: &mut Painter,
        look: &Look,
        left: Rect,
        history: &History,
        selected: Option<CaptureId>,
        (hover, focus): (Option<Hit>, Option<Hit>),
    ) {
        let count = history.entries.len();
        shell::draw_library_row(p, look, left, count, hover == Some(Hit::Library));
        if focus == Some(Hit::Library) {
            focus::draw_ring(p, &look.pal, shell::library_row(left), R_CONTROL);
        }
        let clip = p.clip(pane(left));
        let shown = self.range(left);
        for index in shown.clone() {
            let (Some(entry), Some(r)) = (history.entries.get(index), self.thumb(left, index))
            else {
                continue;
            };
            let id = entry.capture.id;
            if let Some(label) = &self.rows[index].label {
                let y = r.y - LABEL_H + S3;
                p.text(Face::Ui, T_MICRO, r.x, y, label, look.pal.muted, r.w);
            }
            if Some(id) == selected {
                p.rbox(r.inset(-4.), R_SMALL + 4., look.pal.accent);
                p.rbox(r.inset(-2.), R_SMALL + 2., look.chrome());
            } else if hover == Some(Hit::Capture(id)) {
                p.rbox(r.inset(-4.), R_SMALL + 4., look.hover(look.chrome()));
            }
            self.draw_thumb(p, look, r, entry, history);
            if focus == Some(Hit::Capture(id)) {
                focus::draw_ring(p, &look.pal, r.inset(-4.), R_SMALL + 4.);
            }
        }
        p.restore(clip);
        // What scrolled away is not kept.
        if self.cut.len() > 2 * shown.len() + 8 {
            let near = history.entries.get(shown).unwrap_or_default();
            self.cut
                .retain(|id, _| near.iter().any(|entry| entry.capture.id == *id));
        }
    }

    /// Draws the scrollbar while the pointer is over the strip or it scrolls.
    pub fn draw_bar(&self, p: &mut Painter, look: &Look, anim: &mut Animator, left: Rect) {
        let gliding = !self.scroll.at_rest(anim, SCROLL);
        if let Some((track, thumb)) = self.scrollbar(left)
            && (self.over || gliding || self.held.is_some())
        {
            let held = self.held.is_some();
            draw_scrollbar_animated(p, &look.pal, anim, BAR, track, thumb, held);
        }
    }

    fn draw_thumb(
        &mut self,
        p: &mut Painter,
        look: &Look,
        r: Rect,
        entry: &HistoryEntry,
        history: &History,
    ) {
        let capture = &entry.capture;
        let id = capture.id;
        if !self.cut.contains_key(&id)
            && let Some(part) = history
                .picture(id)
                .and_then(|image| grid::cut(image, r.w / r.h))
        {
            self.cut.insert(id, Picture::new(part));
        }
        if let Some(picture) = self.cut.get_mut(&id) {
            picture.draw(p, r, R_SMALL, 1.);
        } else {
            p.rbox(r, R_SMALL, look.blank(look.chrome()));
            // One that was tried and cannot be shown says what it is.
            if history.thumbnails.contains_key(&id) {
                let icon = match capture.kind {
                    CaptureKind::Recording => parts::icons::VIDEO,
                    _ => parts::icons::CAMERA,
                };
                p.icon(icon, 16., r.cx(), r.cy(), look.pal.muted);
            }
        }
        parts::thumb_edge(p, look, r);
        if let Some(finished) = &capture.finished {
            parts::length_plate(p, r.x + S1, r.bottom() - S1, finished.duration_ms);
        }
        if capture.starred {
            parts::star_mark(p, r.right() - 13., r.y + 13.);
        }
    }
}

/// A capture in one line, for a screen reader: "Weekly orders, Fennel, Today 14:02, screenshot,
/// annotated".
pub(super) fn words(entry: &HistoryEntry, today: Date) -> String {
    let about = About::of(entry, today);
    let capture = &entry.capture;
    let mut all = vec![
        about.title,
        about.program,
        format!("{} {}", about.day, about.clock),
    ];
    all.push(match capture.kind {
        CaptureKind::Recording => "recording".into(),
        _ => "screenshot".into(),
    });
    for (mark, word) in [
        (capture.annotated, "annotated"),
        (capture.starred, "starred"),
    ] {
        if mark {
            all.push(word.into());
        }
    }
    all.retain(|word| !word.is_empty());
    all.join(", ")
}

/// The tooltip of a thumbnail.
pub(super) fn tip(entry: &HistoryEntry, today: Date) -> String {
    let mut tip = About::of(entry, today).tip();
    if entry.directory.is_none() {
        tip.push_str("\nIts files are missing");
    }
    tip
}

impl History {
    /// Shows captures as starred or not before the journal says so. Their thumbnails stay.
    pub fn mark_starred(&mut self, ids: &[CaptureId], on: bool) {
        for entry in &mut self.entries {
            if ids.contains(&entry.capture.id) {
                entry.capture.starred = on;
            }
        }
        for (entry, _) in self.thumbnails.values_mut() {
            if ids.contains(&entry.capture.id) {
                entry.capture.starred = on;
            }
        }
    }

    /// Draws a capture's thumbnail cut to fill `r`, with its marks, or says what is missing.
    pub fn draw_picture(&self, p: &mut Painter, look: &Look, r: Rect, entry: &HistoryEntry) {
        let pal = &look.pal;
        let capture = &entry.capture;
        if let Some(image) = self.picture(capture.id) {
            parts::cover(p, image, r);
        } else {
            p.fill(r, pal.field);
            let label = match (&entry.directory, &capture.kind) {
                (None, _) => "Missing files",
                (_, CaptureKind::Recording) => "Recording",
                _ => "Screenshot",
            };
            p.text_center(Face::Ui, T_MICRO, r, label, pal.muted);
        }
        parts::thumb_edge(p, look, r);
        if let Some(finished) = &capture.finished {
            parts::length_plate(p, r.x + S1, r.bottom() - S1, finished.duration_ms);
        }
        if capture.starred {
            parts::star_mark(p, r.right() - 13., r.y + 13.);
        }
    }
}

/// A capture's date and time.
pub(super) fn when(entry: &HistoryEntry) -> String {
    mdcap_library::local_fields(entry.capture.time_ms).map_or_else(
        |_| entry.capture.id.to_text(),
        |f| format!("{:02}/{:02}  {:02}:{:02}", f.day, f.month, f.hour, f.minute),
    )
}

#[cfg(test)]
mod tests {
    use super::super::shell::{STRIP_W, TITLE_H, View, Words};
    use super::*;
    use mdcap_model::journal::Capture;

    fn history(count: u64) -> History {
        let mut history = History::default();
        history.replace(
            (0..count)
                .map(|n| {
                    let mut capture =
                        Capture::new(CaptureId::new(n, 0), n, CaptureKind::Screenshot);
                    // Wide, square and tall ones in turn.
                    (capture.width, capture.height) =
                        [(1600, 400), (900, 900), (400, 1600)][n as usize % 3];
                    HistoryEntry {
                        capture,
                        directory: None,
                        journal_uncertain: false,
                        annotation_uncertain: false,
                        stray_damage: false,
                    }
                })
                .collect(),
        );
        history
    }

    fn strip(history: &History) -> Strip {
        let mut strip = Strip::default();
        strip.follow(history, Date::new(2026, 12, 23));
        strip
    }

    /// Puts the strip where its scrolling leads, as a frame at rest does.
    fn rest(strip: &mut Strip, left: Rect) {
        let mut anim = Animator::new();
        anim.set_system_reduced(true);
        strip.frame(&mut anim, left, 1.);
    }

    fn left(h: f32) -> Rect {
        let s = shell::shell(1120., h, View::Editor, Words::default());
        s.left.unwrap()
    }

    #[test]
    fn thumbnails_keep_their_shapes_between_their_least_and_greatest_height() {
        let day = Date::new(2026, 12, 23);
        let before = Date::new(2026, 12, 22);
        let shapes = [
            (8., day),
            (1.6, day),
            (1., day),
            (0.2, before),
            (0., before),
        ];
        let (rows, height) = strip_rows(&shapes, 104., day);
        let heights: Vec<f32> = rows.iter().map(|row| row.h).collect();
        assert_eq!(heights, [44., 65., 104., 104., 104.]);
        // The first thumbnail starts where a fitted picture does.
        assert_eq!(rows[0].y, S6);
        let labels: Vec<_> = rows.iter().map(|row| row.label.as_deref()).collect();
        assert_eq!(labels, [Some("Today"), None, None, Some("Yesterday"), None]);
        for pair in rows.windows(2) {
            let band = if pair[1].label.is_some() { LABEL_H } else { 0. };
            assert_eq!(pair[1].y, pair[0].y + pair[0].h + S3 + band);
        }
        assert_eq!(height, rows[4].y + rows[4].h + S3);
        assert_eq!(strip_rows(&[], 104., day), (Vec::new(), 0.));
    }

    #[test]
    fn the_shape_is_the_selections_and_not_the_whole_screens() {
        let mut entry = history(1).entries.remove(0);
        assert_eq!(size(&entry), (1600, 400));
        entry.capture.extras.used = vec!["selection=-20,10,300,600".into()];
        assert_eq!((size(&entry), shape(&entry)), ((300, 600), 0.5));
        entry.capture.extras.used = vec!["selection=none".into()];
        assert_eq!(size(&entry), (1600, 400));
    }

    #[test]
    fn a_thumbnail_is_hit_where_it_is_drawn() {
        let (history, left) = (history(40), left(740.));
        let mut strip = strip(&history);
        assert!(strip.wheel(left, -300.));
        rest(&mut strip, left);
        let shown = strip.range(left);
        assert!(shown.start > 0);
        let pane = pane(left);
        for index in shown {
            let r = strip.thumb(left, index).unwrap();
            let id = history.entries[index].capture.id;
            assert!(r.right() < STRIP_W);
            if pane.contains(r.cx(), r.cy()) {
                let hit = strip.hit(&history, left, r.cx(), r.cy());
                assert_eq!(hit, Some(Hit::Capture(id)));
                assert_eq!(strip.place(&history, left, id), Some(r));
            }
        }
        let row = shell::library_row(left);
        let hit = strip.hit(&history, left, row.cx(), row.cy());
        assert_eq!(hit, Some(Hit::Library));
        assert_eq!(strip.hit(&history, left, row.cx(), TITLE_H - 1.), None);
        assert_eq!(strip.hit(&history, left, STRIP_W + 1., 300.), None);
    }

    #[test]
    fn revealing_a_capture_scrolls_as_little_as_shows_it_whole() {
        let (history, left) = (history(40), left(740.));
        let mut strip = strip(&history);
        let whole = |strip: &Strip, index: usize| {
            let (r, pane) = (strip.thumb(left, index).unwrap(), pane(left));
            r.y >= pane.y && r.bottom() <= pane.bottom()
        };
        rest(&mut strip, left);
        strip.reveal(left, 2);
        rest(&mut strip, left);
        assert_eq!(strip.offset, 0., "it was in view already");
        strip.reveal(left, 20);
        rest(&mut strip, left);
        assert!(whole(&strip, 20) && !whole(&strip, 21));
        let at = strip.offset;
        strip.reveal(left, 19);
        rest(&mut strip, left);
        assert_eq!(strip.offset, at);
        strip.reveal(left, 0);
        rest(&mut strip, left);
        assert_eq!(strip.offset, 0., "with the day's name over it");
        assert!(strip.wheel(left, -1.0e6));
        rest(&mut strip, left);
        assert_eq!(strip.range(left).end, 40);
        assert!(whole(&strip, 39));
    }

    #[test]
    fn a_refresh_keeps_the_place_and_an_empty_or_low_strip_shows_nothing_wrong() {
        let (mut history, left) = (history(40), left(740.));
        let mut strip = strip(&history);
        strip.wheel(left, -300.);
        rest(&mut strip, left);
        let at = strip.offset;
        let entries = history.entries.clone();
        history.replace(entries);
        strip.follow(&history, Date::new(2026, 12, 23));
        rest(&mut strip, left);
        assert_eq!(strip.offset, at);
        history.replace(Vec::new());
        strip.follow(&history, Date::new(2026, 12, 23));
        rest(&mut strip, left);
        assert_eq!((strip.range(left), strip.offset), (0..0, 0.));
        assert_eq!(strip.hit(&history, left, 60., 200.), None);
        let low = Rect::new(0., 40., STRIP_W, 20.);
        assert_eq!(strip.hit(&history, low, 60., 100.), None);
    }

    #[test]
    fn the_scrollbars_thumb_scrolls_from_end_to_end() {
        let (history, left) = (history(40), left(740.));
        let mut strip = strip(&history);
        rest(&mut strip, left);
        let (track, thumb) = strip.scrollbar(left).unwrap();
        assert!(track.x >= left.right() - S3, "beside the thumbnails");
        assert!(strip.press_bar(left, thumb.cx(), thumb.y + 2.));
        assert!(strip.pointer(left, Some((thumb.cx(), 1.0e4))));
        rest(&mut strip, left);
        assert_eq!(strip.range(left).end, 40);
        assert!(strip.release() && !strip.release());
        assert!(!strip.press_bar(left, 60., 200.));
    }
}
