//! The strip: the left column over a capture. The Library row, then the newest captures, each a
//! thumbnail with its time under it.

use super::{
    CaptureId,
    library::History,
    look::*,
    parts,
    shell::{self, BAR_H},
};
use mdcap_library::HistoryEntry;
use mdcap_model::journal::CaptureKind;
use mdshared_ui::gfx::{Face, Painter, Rect};
use std::ops::Range;

/// A thumbnail and its time under it, and the room to the next.
const THUMB_H: f32 = 64.;
const ROW: f32 = 92.;

/// What the strip has under a point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    /// The Library row.
    Library,
    Capture(CaptureId),
}

/// Where the thumbnails scroll: under the command bar's line, to the window's bottom.
fn pane(left: Rect) -> Rect {
    let y = left.y + BAR_H + 1.;
    Rect::new(left.x, y, left.w, (left.bottom() - y).max(0.))
}

/// The thumbnail in place `index` from the strip's top.
fn thumb(left: Rect, index: usize) -> Rect {
    let y = pane(left).y + S2 + index as f32 * ROW;
    Rect::new(left.x + S3, y, left.w - 2. * S3, THUMB_H)
}

/// How many captures fit.
fn fits(left: Rect) -> usize {
    (((pane(left).h - S2) / ROW).floor().max(0.) as usize).max(1)
}

impl History {
    /// The entries the strip shows.
    pub fn strip_range(&self, left: Rect) -> Range<usize> {
        let fits = fits(left);
        let from = self.strip_from.min(self.entries.len().saturating_sub(fits));
        from..(from + fits).min(self.entries.len())
    }

    /// Scrolls the strip by `delta` captures.
    pub fn scroll_strip(&mut self, left: Rect, delta: isize) {
        let last = self.entries.len().saturating_sub(fits(left));
        self.strip_from = self
            .strip_from
            .min(last)
            .saturating_add_signed(delta)
            .min(last);
    }

    /// Scrolls the strip as little as shows `id`.
    pub fn reveal(&mut self, left: Rect, id: CaptureId) {
        if let Some(index) = self.entries.iter().position(|e| e.capture.id == id) {
            let from = (index + 1).saturating_sub(fits(left));
            self.strip_from = self.strip_from.min(index).max(from);
        }
    }

    /// What the strip has at a point.
    pub fn strip_hit(&self, left: Rect, x: f32, y: f32) -> Option<Hit> {
        if shell::library_row(left).contains(x, y) {
            return Some(Hit::Library);
        }
        let pane = pane(left);
        if !pane.contains(x, y) {
            return None;
        }
        let index = ((y - pane.y) / ROW) as usize;
        let shown = &self.entries[self.strip_range(left)];
        shown.get(index).map(|e| Hit::Capture(e.capture.id))
    }

    /// Draws the strip over the chrome.
    pub fn draw_strip(
        &self,
        p: &mut Painter,
        look: &Look,
        left: Rect,
        selected: Option<CaptureId>,
        hover: Option<Hit>,
    ) {
        let pal = &look.pal;
        let count = self.entries.len();
        shell::draw_library_row(p, look, left, count, hover == Some(Hit::Library));
        let pane = pane(left);
        let clip = p.clip(pane);
        let shown = self.strip_range(left);
        for (i, entry) in self.entries[shown.clone()].iter().enumerate() {
            let r = thumb(left, i);
            let id = entry.capture.id;
            if Some(id) == selected {
                p.rbox(r.inset(-4.), R_SMALL + 4., pal.accent);
                p.rbox(r.inset(-2.), R_SMALL + 2., look.chrome());
            } else if hover == Some(Hit::Capture(id)) {
                p.rbox(r.inset(-4.), R_SMALL + 4., look.hover(look.chrome()));
            }
            self.draw_picture(p, look, r, entry);
            p.text(
                Face::Ui,
                T_MICRO,
                r.x,
                r.bottom() + 12.,
                &when(entry),
                pal.muted,
                r.w,
            );
        }
        p.restore(clip);
        if count > shown.len() {
            let all = count as f32;
            let y = pane.y + pane.h * shown.start as f32 / all;
            let h = (pane.h * shown.len() as f32 / all).max(8.);
            let bar = Rect::new(left.right() - 5., y, 3., h);
            p.rbox(bar, 1.5, pal.thumb);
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
                .map(|n| HistoryEntry {
                    capture: Capture::new(CaptureId::new(n, 0), n, CaptureKind::Screenshot),
                    directory: None,
                    journal_uncertain: false,
                    annotation_uncertain: false,
                    stray_damage: false,
                })
                .collect(),
        );
        history
    }

    fn left(h: f32) -> Rect {
        let s = shell::shell(1120., h, View::Editor, Words::default());
        s.left.unwrap()
    }

    #[test]
    fn a_thumbnail_is_hit_where_it_is_drawn() {
        let (mut history, left) = (history(20), left(740.));
        history.scroll_strip(left, 3);
        let shown = history.strip_range(left);
        assert_eq!(shown.start, 3);
        for (i, index) in shown.enumerate() {
            let r = thumb(left, i);
            let id = history.entries[index].capture.id;
            let hit = history.strip_hit(left, r.cx(), r.cy());
            assert_eq!(hit, Some(Hit::Capture(id)));
            assert!(r.bottom() <= left.bottom() && r.right() < STRIP_W);
        }
        let row = shell::library_row(left);
        let hit = history.strip_hit(left, row.cx(), row.cy());
        assert_eq!(hit, Some(Hit::Library));
        assert_eq!(history.strip_hit(left, row.cx(), TITLE_H - 1.), None);
        assert_eq!(history.strip_hit(left, STRIP_W + 1., 300.), None);
    }

    #[test]
    fn revealing_a_capture_scrolls_as_little_as_shows_it() {
        let (mut history, left) = (history(20), left(740.));
        let shows = |history: &History, n: u64| {
            let shown = &history.entries[history.strip_range(left)];
            shown.iter().any(|e| e.capture.id == CaptureId::new(n, 0))
        };
        history.reveal(left, CaptureId::new(2, 0));
        assert_eq!(history.strip_range(left).start, 0);
        history.reveal(left, CaptureId::new(15, 0));
        assert!(shows(&history, 15) && !shows(&history, 16));
        history.reveal(left, CaptureId::new(14, 0));
        assert!(shows(&history, 15), "it was in view already");
        history.scroll_strip(left, -100);
        assert_eq!(history.strip_range(left).start, 0);
        history.scroll_strip(left, 100);
        assert_eq!(history.strip_range(left).end, 20);
    }

    #[test]
    fn a_window_too_low_for_a_thumbnail_still_shows_one() {
        let (history, left) = (history(2), left(100.));
        assert_eq!(history.strip_range(left), 0..1);
        assert_eq!(
            super::super::library::History::default().strip_range(left),
            0..0
        );
    }
}
