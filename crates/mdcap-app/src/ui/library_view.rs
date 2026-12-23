//! The Library view: the list at the left, the header and the captures. For now a plain grid of
//! equal cells, a press opening a capture; `docs/ui-design.md`, "Library", is what goes here.

use super::{
    CaptureId, Cx, Event, Msg, Shell,
    captures::when,
    library::History,
    look::*,
    parts,
    shell::{self, Lead, ShellRects},
};
use mdshared_ui::{
    gfx::{Face, Painter, Rect},
    host::Button,
    keys::KeyName,
};
use std::ops::Range;

/// The least width of a cell, a picture's height, and the room for its words and the next row.
const CELL_W: f32 = 180.;
const PICTURE_H: f32 = 132.;
const ROW: f32 = PICTURE_H + 48.;

/// Where the view's parts are on the card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LibraryRects {
    pub head: Rect,
    /// Everything under the header: the info bars and the grid.
    pub content: Rect,
    pub grid: Rect,
    columns: usize,
    cell_w: f32,
}

/// Lays the view out on the card, with `notices` of the content's top taken by info bars.
pub(super) fn layout(s: &ShellRects, notices: f32) -> LibraryRects {
    let head = shell::head(s.card);
    let content = shell::under(s.card, head);
    let pad = if s.card.w < 600. { S4 } else { S6 };
    let top = notices.min(content.h);
    let grid = Rect::new(
        s.card.x + pad,
        content.y + top,
        (s.card.w - 2. * pad).max(0.),
        content.h - top,
    );
    let columns = (((grid.w + S3) / (CELL_W + S3)).floor() as usize).max(1);
    LibraryRects {
        head,
        content,
        grid,
        columns,
        cell_w: (grid.w + S3) / columns as f32 - S3,
    }
}

impl LibraryRects {
    /// The rows that fit in part.
    fn rows(&self) -> usize {
        ((self.grid.h - S2) / ROW).ceil().max(1.) as usize
    }

    /// The entries shown.
    pub fn shown(&self, history: &History) -> Range<usize> {
        let count = history.entries.len();
        let last = count.div_ceil(self.columns).saturating_sub(1);
        let from = history.grid_from.min(last) * self.columns;
        from..(from + self.rows() * self.columns).min(count)
    }

    /// The picture in place `index` from the first shown.
    fn picture(&self, index: usize) -> Rect {
        let (column, row) = (index % self.columns, index / self.columns);
        Rect::new(
            self.grid.x + column as f32 * (self.cell_w + S3),
            self.grid.y + S2 + row as f32 * ROW,
            self.cell_w,
            PICTURE_H,
        )
    }

    /// The capture at a point.
    pub fn hit(&self, history: &History, x: f32, y: f32) -> Option<CaptureId> {
        let shown = self.shown(history);
        if !self.grid.contains(x, y) {
            return None;
        }
        history.entries[shown]
            .iter()
            .enumerate()
            .find(|(i, _)| self.picture(*i).contains(x, y))
            .map(|(_, entry)| entry.capture.id)
    }
}

impl Shell {
    fn library_rects(&self, cx: &Cx<'_, Msg>) -> LibraryRects {
        layout(&self.rects(cx), self.notices.room())
    }

    /// Gives an event to the Library view. The shell and the info bars had it first.
    pub(super) fn library_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) {
        let at = self.library_rects(cx);
        match event {
            Event::PointerMove { x, y } => {
                let hot = at.hit(&self.history, *x, *y);
                if std::mem::replace(&mut self.library_hot, hot) != hot {
                    cx.request_redraw_all();
                }
            }
            Event::PointerLeave => {
                if self.library_hot.take().is_some() {
                    cx.request_redraw_all();
                }
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => {
                if let Some(id) = at.hit(&self.history, *x, *y) {
                    self.show_capture(cx, id);
                }
            }
            Event::Wheel { dy, .. } if *dy != 0. => {
                let rows = self.history.entries.len().div_ceil(at.columns);
                // The last row may come up to the top's place, no further.
                let last = rows.saturating_sub((at.rows() - 1).max(1));
                let from = &mut self.history.grid_from;
                *from = if *dy > 0. {
                    (*from).min(last).saturating_sub(1)
                } else {
                    (*from + 1).min(last)
                };
                cx.request_redraw_all();
            }
            Event::Key(k) if k.name == Some(KeyName::Char('/')) && !k.mods.ctrl && !k.mods.alt => {
                self.focus_search(cx, true);
            }
            Event::Key(k) if k.name == Some(KeyName::Enter) && !k.repeat => {
                self.leave_library(cx);
            }
            _ => {}
        }
    }

    /// Draws the Library view: the list, the header and the grid.
    pub(super) fn draw_library(&self, p: &mut Painter, s: &ShellRects) {
        let look = &self.look;
        let pal = &look.pal;
        let at = layout(s, self.notices.room());
        let count = self.history.entries.len().to_string();
        if let Some(left) = s.left {
            let row = shell::list_row(left, 0);
            let lead = Lead::Icon(parts::icons::APPS);
            shell::draw_list_row(p, look, row, lead, "All captures", &count, true, false);
        }
        let cy = at.head.y + shell::HEAD_CY;
        let title = "All captures";
        let x = at.grid.x;
        let w = p.text(Face::Semibold, T_TITLE, x, cy, title, pal.text, at.grid.w);
        let room = (at.grid.w - w - 10.).max(0.);
        p.text(
            Face::Ui,
            T_BODY,
            x + w + 10.,
            cy + 2.,
            &count,
            pal.muted,
            room,
        );
        if self.history.entries.is_empty() {
            self.draw_no_captures(p, at.grid);
            return;
        }
        let clip = p.clip(at.grid.inset(-S1));
        for (i, entry) in self.history.entries[at.shown(&self.history)]
            .iter()
            .enumerate()
        {
            let r = at.picture(i);
            let id = entry.capture.id;
            if Some(id) == self.id {
                p.rbox(r.inset(-4.), R_SMALL + 4., pal.accent);
                p.rbox(r.inset(-2.), R_SMALL + 2., look.card());
            } else if self.library_hot == Some(id) {
                p.rbox(r.inset(-4.), R_SMALL + 4., look.hover(look.card()));
            }
            self.history.draw_picture(p, look, r, entry);
            let capture = &entry.capture;
            let title = [capture.title.trim(), capture.app.trim()]
                .into_iter()
                .find(|text| !text.is_empty())
                .unwrap_or("Untitled");
            let (x, y) = (r.x, r.bottom());
            p.text(Face::Ui, T_BODY, x, y + 13., title, pal.text, r.w);
            p.text(Face::Ui, T_META, x, y + 30., &when(entry), pal.muted, r.w);
        }
        p.restore(clip);
    }

    /// What the view says with nothing to list: still reading, or nothing captured yet.
    fn draw_no_captures(&self, p: &mut Painter, r: Rect) {
        let pal = &self.look.pal;
        let (title, text) = if self.history.has_snapshot {
            (
                "Nothing captured yet",
                "Take a screenshot to start your library.",
            )
        } else {
            ("Reading the library\u{2026}", "")
        };
        let line = |y: f32, h: f32| Rect::new(r.x, r.cy() + y, r.w, h);
        p.text_center(Face::Semibold, T_TITLE, line(-30., 28.), title, pal.text);
        p.text_center(Face::Ui, T_BODY, line(4., 20.), text, pal.muted);
    }
}

#[cfg(test)]
mod tests {
    use super::super::shell::{View, Words};
    use super::*;
    use mdcap_library::HistoryEntry;
    use mdcap_model::journal::{Capture, CaptureKind};

    #[test]
    fn a_picture_is_hit_where_it_is_drawn_and_cells_fill_the_grid() {
        let mut history = History::default();
        history.replace(
            (0..60)
                .map(|n| HistoryEntry {
                    capture: Capture::new(CaptureId::new(n, 0), n, CaptureKind::Screenshot),
                    directory: None,
                    journal_uncertain: false,
                    annotation_uncertain: false,
                    stray_damage: false,
                })
                .collect(),
        );
        for w in [560., 820., 1120., 1720.] {
            let s = shell::shell(w, 740., View::Library, Words::default());
            let at = layout(&s, 0.);
            history.grid_from = 1;
            let shown = at.shown(&history);
            assert_eq!(shown.start, at.columns);
            assert!(at.cell_w >= CELL_W || at.columns == 1);
            let last = at.picture(at.columns - 1);
            assert!((last.right() - at.grid.right()).abs() < 0.01);
            for (i, index) in shown.enumerate().take(at.columns * 2) {
                let r = at.picture(i);
                let hit = at.hit(&history, r.cx(), r.cy());
                assert_eq!(hit, Some(history.entries[index].capture.id));
            }
            assert_eq!(at.hit(&history, at.head.cx(), at.head.cy()), None);
        }
    }
}
