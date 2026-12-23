//! Drawing the library page: a function of the page's state and the rectangles its layout made.

use mdcap_model::grid::days;
use mdcap_model::grid::rows::{Measures, Rows};
use mdcap_model::ids::CaptureId;
use mdcap_model::search::{Filter, Item, Marks};
use mdshared_ui::anim::{Animator, Easing, Id, Motion, fluent};
use mdshared_ui::check::{Tick, draw_tick};
use mdshared_ui::controls::button;
use mdshared_ui::controls::menu_button;
use mdshared_ui::focus::draw_ring;
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, mix};
use mdshared_ui::glyph;
use mdshared_ui::infobar::draw_infobar;
use mdshared_ui::scroll::draw_scrollbar_animated;
use mdshared_ui::slider::{draw_progress, draw_progress_indeterminate};

use super::super::look::{Look, *};
use super::super::parts::{
    dot, drag_chip, icon_btn, icons, keycaps, keycaps_w, plate, star, star_mark,
};
use super::super::shell::{self, HEAD_CY, HEAD_H, LIST_W, Lead, ListRow};
use super::commands::{self, Command};
use super::parts::{ring, size_text};
use super::{
    AHEAD, CAPTION_H, CLEAR_SEARCH, Menu, Page, Part, Press, RETRY, SCROLL, Thumb, UNREADABLE,
    Want, filter_label, quick_actions, sort_label, tick_rect, want,
};

/// The header and the selection bar change places in this time.
const SWAP: Motion = Motion::tween_ms(120, Easing::Linear);

type Thumbs<'a> = dyn FnMut(Want) -> Thumb + 'a;

/// How a tile is drawn.
#[derive(Clone, Copy, Default)]
struct Pose {
    selected: bool,
    /// The pointer is on it, 0 to 1 while its plate fades.
    hover: f32,
    /// The thing of the tile the pointer is on.
    hot: Option<Part>,
    ring: bool,
}

impl Page {
    /// Draws the page for a window of this size, over a ground already painted: the list on the
    /// chrome, the rest on the card. `thumbs` answers for the thumbnail of each tile in view and
    /// a row beyond, nothing else; it must not decode anything itself.
    pub fn draw(
        &mut self,
        p: &mut Painter,
        look: &Look,
        anim: &mut Animator,
        (w, h): (f32, f32),
        thumbs: &mut Thumbs<'_>,
    ) {
        let pal = &look.pal;
        self.high_contrast = look.high_contrast;
        self.layout(p, w, h);
        let offset = self
            .scroll
            .offset(anim, SCROLL, self.grid.height(), self.body.h);
        self.offset = (offset / p.px()).round() * p.px();
        if self.follow_band() {
            // Also without motion, where the scroll itself asks for no frame.
            anim.wake_at(std::time::Instant::now());
        }
        self.hot = self
            .pointer
            .filter(|_| self.press.is_none())
            .and_then(|(x, y)| self.hit(x, y))
            .or(match self.press {
                // A press keeps what it began on lit while the pointer stays on it.
                Some(Press::Part(part)) => self
                    .pointer
                    .filter(|&(x, y)| self.hit(x, y) == Some(part))
                    .map(|_| part),
                _ => None,
            });
        self.draw_list(p, look);
        if self.is_empty() && !self.reading && !self.searching() {
            self.waiting = false;
            self.draw_empty(p, look);
            self.draw_repair(p, look);
            return;
        }
        let old = p.clip(self.body);
        if self.unreadable {
            self.draw_nothing(p, look);
        } else if self.reading {
            self.draw_skeleton(p, look);
        } else if self.listing.ids.is_empty() {
            self.waiting = false;
            self.draw_nothing(p, look);
        } else {
            self.draw_tiles(p, look, anim, thumbs);
        }
        p.restore(old);
        self.draw_header(p, look, anim, thumbs);
        self.draw_repair(p, look);
        if let Some((track, thumb)) = self.scrollbar() {
            let active =
                matches!(self.press, Some(Press::Thumb(_))) || self.hot == Some(Part::Scrollbar);
            draw_scrollbar_animated(p, pal, anim, "library-bar-y", track, thumb, active);
        }
    }

    fn stand(&self, part: Part) -> button::Look {
        button::Look {
            hovered: self.hot == Some(part),
            pressed: matches!(self.press, Some(Press::Part(down)) if down == part),
            focused: self.ring && self.focus == Some(part),
            high_contrast: self.high_contrast,
            ..button::Look::default()
        }
    }

    fn draw_repair(&mut self, p: &mut Painter, look: &Look) {
        let pal = &look.pal;
        if let Some((bar, r)) = &self.repair {
            let hover = self.pointer.and_then(|(x, y)| bar.hit(p, *r, x, y));
            draw_infobar(p, pal, *r, bar, hover);
            if self.ring
                && self.focus == Some(Part::Repair)
                && let Some(r) = self.rect(Part::Repair)
            {
                draw_ring(p, pal, r, button::RADIUS);
            }
        }
    }

    // ---- The list ----------------------------------------------------------------------------

    fn draw_list(&self, p: &mut Painter, look: &Look) {
        let pal = &look.pal;
        if self.frame.side.is_none() {
            return;
        }
        let count = |n: usize| {
            if self.reading {
                String::new()
            } else {
                n.to_string()
            }
        };
        let mut programs = None;
        for &(part, r) in &self.controls {
            let (icon, label, number, on) = match part {
                Part::Kind(kind) => (
                    kind_icon(kind),
                    filter_label(kind),
                    count(self.counts.of(kind)),
                    self.view.program.is_none() && self.view.filter == kind,
                ),
                Part::Program(at) => {
                    programs.get_or_insert(r.y);
                    let Some(program) = self.programs.get(at) else {
                        continue;
                    };
                    let on = self.view.program.as_ref() == Some(&program.key);
                    ("", program.name.as_str(), count(program.count), on)
                }
                Part::MorePrograms => {
                    programs.get_or_insert(r.y);
                    (glyph::MORE, "More…", String::new(), false)
                }
                _ => continue,
            };
            // With a program chosen its kind stays marked, more quietly: both hold.
            let under = matches!(part, Part::Kind(kind)
                if self.view.program.is_some() && kind == self.view.filter && kind != Filter::All);
            let open = part == Part::MorePrograms && self.open == Some(Menu::Programs);
            let row = ListRow {
                lead: match part {
                    Part::Program(at) => {
                        let colour = self.programs.get(at).map(|p| self.colours.get(&p.key));
                        Lead::Dot(colour.flatten().copied().unwrap_or(pal.muted))
                    }
                    _ => Lead::Icon(icon),
                },
                label,
                count: &number,
                chosen: on,
                hovered: self.hot == Some(part) || open || under,
                focused: self.stand(part).focused,
            };
            shell::draw_list_row(p, look, r, &row);
        }
        if let Some(y) = programs {
            let cy = y - 14.0;
            p.text(
                Face::Semibold,
                T_MICRO,
                20.0,
                cy,
                "Programs",
                pal.muted,
                LIST_W - 40.0,
            );
        }
        self.draw_storage(p, look);
    }

    fn draw_storage(&self, p: &mut Painter, look: &Look) {
        let pal = &look.pal;
        let Some(r) = self.rect(Part::Storage) else {
            return;
        };
        let y = r.y - 4.0;
        if self.hot == Some(Part::Storage) {
            p.rbox(r, button::RADIUS, look.hover(pal.title));
        }
        let px = p.px();
        p.fill(Rect::new(16.0, y, LIST_W - 32.0, px), pal.line);
        let empty = self.is_empty() && !self.reading;
        let used = match (self.storage.bytes, self.storage.limit) {
            _ if empty => "Empty".into(),
            (None, _) => String::new(),
            (Some(bytes), None) => size_text(bytes),
            (Some(bytes), Some(limit)) => {
                let (used, limit) = (size_text(bytes), size_text(limit));
                // "6.2 of 20 GB": one unit is enough when both have it.
                match (used.split_once(' '), limit.split_once(' ')) {
                    (Some((n, a)), Some((_, b))) if a == b => format!("{n} of {}", whole(&limit)),
                    _ => format!("{used} of {}", whole(&limit)),
                }
            }
        };
        p.text(Face::Ui, T_META, 20.0, y + 22.0, "Library", pal.text, 80.0);
        p.text_right(Face::Ui, T_META, LIST_W - 20.0, y + 22.0, &used, pal.muted);
        let mut under = y + 40.0;
        if let Some(limit) = self.storage.limit {
            let share = self.storage.bytes.unwrap_or(0) as f32 / limit.max(1) as f32;
            let bar = Rect::new(20.0, y + 36.0, LIST_W - 40.0, 4.0);
            draw_progress(p, pal, bar, share.clamp(0.0, 1.0));
            under = y + 52.0;
        }
        if let Some(rule) = &self.storage.rule {
            p.text(
                Face::Ui,
                T_MICRO,
                20.0,
                under,
                rule,
                pal.muted,
                LIST_W - 32.0,
            );
        }
        if self.stand(Part::Storage).focused {
            draw_ring(p, pal, r.inset(3.0), button::RADIUS - 1.0);
        }
    }

    // ---- The header --------------------------------------------------------------------------

    fn draw_header(
        &mut self,
        p: &mut Painter,
        look: &Look,
        anim: &mut Animator,
        thumbs: &mut Thumbs<'_>,
    ) {
        let pal = &look.pal;
        let card = self.frame.card;
        let chosen = !self.choice.is_empty();
        if chosen {
            self.selected = self.choice.len();
        }
        let t = anim.toggle("library-selection", chosen, SWAP);
        let head = Rect::new(card.x + 1.0, card.y + 1.0, card.w - 1.0, HEAD_H - 3.0);
        // The one that is there; while they change places, the other fades out over it.
        let bars = |page: &Page, p: &mut Painter, bar: bool, thumbs: &mut Thumbs<'_>| {
            if bar {
                page.draw_selection_bar(p, look, thumbs);
            } else {
                page.draw_title(p, look);
            }
        };
        if t > 0.0 && t < 1.0 {
            bars(self, p, !chosen, thumbs);
            let under = p.snapshot(head);
            p.fill(head, pal.page);
            bars(self, p, chosen, thumbs);
            p.fade(&under, if chosen { t } else { 1.0 - t });
        } else {
            bars(self, p, chosen, thumbs);
        }
        if self.reading && !self.unreadable || self.waiting {
            let line = Rect::new(card.x + 1.0, card.y + HEAD_H - 2.0, card.w - 1.0, 2.0);
            draw_progress_indeterminate(p, pal, anim, "library-loading", line);
        }
    }

    fn draw_title(&self, p: &mut Painter, look: &Look) {
        let pal = &look.pal;
        let card = self.frame.card;
        let cy = card.y + HEAD_CY;
        let x = card.x + self.frame.pad();
        let title = if self.searching() {
            "Results"
        } else {
            self.title()
        };
        let place = |part| {
            let found = self.title_bar.iter().find(|(other, _)| *other == part);
            found.map(|(_, r)| *r)
        };
        if let Some(r) = place(Part::Title) {
            let stand = self.stand(Part::Title);
            if self.open == Some(Menu::Filter) || stand.pressed {
                p.rbox(r, button::RADIUS, pal.press);
            } else if stand.hovered {
                p.rbox(r, button::RADIUS, look.hover(pal.page));
            }
            if stand.focused {
                draw_ring(p, pal, r, button::RADIUS);
            }
        }
        let room = self.title_room();
        let mut end = x + p.text(Face::Semibold, T_TITLE, x, cy, title, pal.text, room);
        if self.title_is_menu() {
            p.icon(glyph::DOWN, 14.0, end + 12.0, cy + 1.0, pal.muted);
            end += 28.0;
        } else {
            end += 10.0;
        }
        let sort = place(Part::Sort);
        let right = sort.map_or(card.right() - 16.0, |r| r.x);
        let (found, searched) = (self.listing.ids.len(), self.listing.searched);
        let count = match found {
            _ if self.reading => String::new(),
            _ if !self.searching() => found.to_string(),
            0 => format!("0 of {searched}"),
            _ => format!("{found} of {searched} for “{}”", self.typed),
        };
        let room = (right - end - 12.0).max(0.0);
        p.text(Face::Ui, T_BODY, end, cy + 2.0, &count, pal.muted, room);
        if let Some(r) = sort {
            let stand = button::Look {
                open: self.open == Some(Menu::Sort),
                ..self.stand(Part::Sort)
            };
            let label = sort_label(self.view.sort);
            menu_button::draw(p, pal, r, label, button::Kind::Subtle, stand);
        }
    }

    /// Drawn also while it fades away, with nothing selected any more.
    fn draw_selection_bar(&self, p: &mut Painter, look: &Look, thumbs: &mut Thumbs<'_>) {
        let pal = &look.pal;
        let card = self.frame.card;
        let cy = card.y + HEAD_CY;
        let ids = self.selection();
        let x = card.x + 16.0 + 32.0 + 8.0;
        let words = format!("{} selected", self.selected);
        let star_at = self.choice_bar.iter().find(|(part, _)| *part == Part::Star);
        let room = (star_at.map_or(card.right(), |(_, r)| r.x) - x - 8.0).max(0.0);
        p.text(Face::Semibold, T_TITLE, x, cy, &words, pal.text, room);
        // Nothing of the selection has files to give.
        let gone = !ids.is_empty() && self.present(ids.clone()).is_empty();
        for &(part, r) in &self.choice_bar {
            let stand = self.stand(part);
            match part {
                Part::Clear => icon_btn(p, look, r, glyph::CLOSE, stand),
                Part::Star if self.all_starred(&ids) => {
                    icon_btn(p, look, r, "", stand);
                    star(p, r.cx(), r.cy());
                }
                Part::Star => icon_btn(p, look, r, icons::STAR, stand),
                Part::Delete => icon_btn(p, look, r, glyph::DELETE, stand),
                Part::More => {
                    let open = self.open.is_some() && self.opener == Some(Part::More);
                    icon_btn(p, look, r, glyph::MORE, button::Look { open, ..stand });
                }
                Part::Drag => {
                    let first = ids.first().and_then(|&id| self.item(id));
                    let ask = first.map(|item| want(item.id, item.aspect(), 1.0 / p.px()));
                    let image = match ask.map(&mut *thumbs) {
                        Some(Thumb::Ready(image)) => Some(image),
                        _ => None,
                    };
                    let stand = button::Look {
                        disabled: gone,
                        ..stand
                    };
                    let image = image.as_deref();
                    drag_chip(p, look, r, image, pal.page, ids.len() > 1, stand);
                }
                Part::SaveAs | Part::Copy => {
                    let (command, kind) = if part == Part::Copy {
                        (Command::Copy, button::Kind::Primary)
                    } else {
                        (Command::SaveAs, button::Kind::Secondary)
                    };
                    let commands::Face { icon, label, .. } = command.face();
                    let stand = button::Look {
                        disabled: gone,
                        ..stand
                    };
                    button::draw_with_icon(p, pal, r, Some(icon), label, kind, stand);
                }
                _ => {}
            }
        }
    }

    // ---- The tiles ---------------------------------------------------------------------------

    fn draw_tiles(
        &mut self,
        p: &mut Painter,
        look: &Look,
        anim: &mut Animator,
        thumbs: &mut Thumbs<'_>,
    ) {
        let scale = 1.0 / p.px();
        let (top, bottom) = (self.offset, self.offset + self.body.h);
        let near = self.grid.visible(top - AHEAD, bottom + AHEAD);
        let seen = self.grid.visible(top, bottom);
        self.waiting = false;
        let hot = self.hot;
        for at in near.clone() {
            let Some(item) = self.listed_item(at) else {
                continue;
            };
            let id = item.id;
            let thumb = if item.missing {
                Thumb::Failed
            } else {
                thumbs(want(id, item.aspect(), scale))
            };
            if !seen.contains(&at) {
                continue;
            }
            self.waiting |= matches!(thumb, Thumb::Loading);
            let Some(r) = self.tile_rect(at) else {
                continue;
            };
            let over = hot.and_then(Part::tile) == Some(at);
            let fade = anim.toggle(Id::new("library-tile").with(id), over, fluent::FADE);
            let pose = Pose {
                selected: self.choice.contains(id),
                hover: fade,
                hot: hot.filter(|_| over),
                ring: self.ring && self.focus.is_none() && self.choice.cursor() == Some(id),
            };
            self.draw_tile(p, look, at, r, pose, thumb);
        }
        if self.shown.len() > 2 * near.len() + 8 {
            let keep = &self.listing.ids[near];
            self.shown.keep(|id| keep.contains(&id));
        }
        self.draw_headings(p, look, top, bottom);
        self.draw_band(p, look);
    }

    fn draw_headings(&self, p: &mut Painter, look: &Look, top: f32, bottom: f32) {
        let pal = &look.pal;
        let x = self.origin().0;
        for (at, section) in self.grid.sections(top, bottom) {
            let Some(group) = self.groups.get(at) else {
                continue;
            };
            let mut y = self.origin().1 + section.y;
            if y < self.body.y {
                // Its day is scrolling by: it stays at the top until the next day pushes it out.
                let h = self.measures.heading;
                y = self.body.y.min(self.origin().1 + section.end - h);
                p.fill(
                    Rect::new(self.body.x + 1.0, y, self.body.w - 13.0, h),
                    pal.page,
                );
            }
            let cy = y + 14.0;
            let w = p.text(
                Face::Semibold,
                T_STRONG,
                x,
                cy,
                &group.name,
                pal.text,
                260.0,
            );
            let room = (self.measures.width - w - 10.0).max(0.0);
            p.text(
                Face::Ui,
                T_META,
                x + w + 10.0,
                cy + 0.5,
                &group.detail,
                pal.muted,
                room,
            );
        }
    }

    fn draw_tile(
        &mut self,
        p: &mut Painter,
        look: &Look,
        at: usize,
        r: Rect,
        pose: Pose,
        thumb: Thumb,
    ) {
        let pal = &look.pal;
        let Some(&id) = self.listing.ids.get(at) else {
            return;
        };
        let plate_r = Rect::new(r.x - 5.0, r.y - 5.0, r.w + 10.0, r.h + CAPTION_H + 8.0);
        let ground = if pose.selected {
            look.tint(pal.page)
        } else {
            mix(pal.page, look.hover(pal.page), pose.hover)
        };
        if pose.selected || pose.hover > 0.0 {
            p.rbox(plate_r, R_CARD, ground);
        }
        if pose.ring {
            draw_ring(p, pal, plate_r.inset(2.0), R_CARD - 2.0);
        }
        self.draw_picture(p, look, id, r, &thumb);
        let Some(item) = self.item(id) else { return };
        let hot = pose.hot.is_some();
        if hot {
            let old = p.clip(r);
            for i in 0..22 {
                let line = Rect::new(r.x, r.y + i as f32 * 2.0, r.w, 2.0);
                p.fill_a(line, BLACK, 0.34 * (1.0 - i as f32 / 22.0));
            }
            p.restore(old);
            p.round_off(r, R_SMALL, ground);
        }
        if pose.selected {
            ring(p, r.inset(-1.0), R_SMALL + 1.0, 2.0, pal.accent);
        } else {
            let edge = if pal.dark { WHITE } else { BLACK };
            let c = mix(pal.page, edge, if pal.dark { 0.14 } else { 0.16 });
            let px = p.px();
            ring(p, r, R_SMALL, px, c);
        }
        // Marks.
        if hot {
            for (part, q) in quick_actions(r, at) {
                let lit = pose.hot == Some(part);
                p.rbox_a(q, 6.0, PLATE, if lit { 0.92 } else { 0.74 });
                match part {
                    Part::TileCopy(_) => p.icon(glyph::COPY, 14.0, q.cx(), q.cy(), WHITE),
                    Part::TileMore(_) => p.icon(glyph::MORE, 14.0, q.cx(), q.cy(), WHITE),
                    _ if item.starred => star(p, q.cx(), q.cy()),
                    _ => p.icon(icons::STAR, 14.0, q.cx(), q.cy(), WHITE),
                }
            }
        } else if item.starred {
            star_mark(p, r.right() - 13.0, r.y + 13.0);
        }
        let mut x = r.x + 4.0;
        if let Some(length) = item.length() {
            x += plate(p, x, r.bottom() - 4.0, Some(glyph::PLAY), &length) + 4.0;
        }
        if self.hdr.contains(&id) {
            plate(p, x, r.bottom() - 4.0, None, "HDR");
        }
        let tick = tick_rect(r);
        if pose.selected {
            p.rbox(tick.inset(-1.5), 5.5, WHITE);
            draw_tick(p, pal, tick, Tick::new(true));
        } else if hot {
            let lit = pose.hot == Some(Part::Tick(at));
            p.rbox_a(tick, 4.0, PLATE, if lit { 0.8 } else { 0.5 });
            ring(p, tick, 4.0, 1.5, WHITE);
        }
        // The two lines.
        let cy = r.bottom() + 13.0;
        let (x, mut room) = (r.x + 1.0, r.w - 2.0);
        let marks = if self.searching() {
            self.index.marks(id, &self.view.query)
        } else {
            Marks::default()
        };
        let (title, title_marks) = if item.title.trim().is_empty() {
            let kind = if item.recording {
                "Recording"
            } else {
                "Screenshot"
            };
            (kind, Vec::new())
        } else {
            (item.title.as_str(), marks.title)
        };
        let second = format!("{} · {}", item.app, self.when(at, item));
        let line = (x, cy + 17.0, room);
        marked(p, look, T_META, line, &second, pal.muted, &marks.app);
        if item.annotated && room > 90.0 {
            p.icon(icons::PEN_MARK, 12.0, r.right() - 7.0, cy, pal.faint);
            room -= 18.0;
        }
        marked(
            p,
            look,
            T_BODY,
            (x, cy, room),
            title,
            pal.text,
            &title_marks,
        );
    }

    /// The time alone where a heading names the day; otherwise the day with it.
    fn when(&self, at: usize, item: &Item) -> String {
        let group = self.groups.partition_point(|group| group.range.end <= at);
        match self.groups.get(group) {
            Some(group) if !group.several => item.taken.clock(),
            _ => days::when(item.taken.day, &item.taken.clock(), self.today),
        }
    }

    fn draw_picture(
        &mut self,
        p: &mut Painter,
        look: &Look,
        id: CaptureId,
        r: Rect,
        thumb: &Thumb,
    ) {
        let pal = &look.pal;
        if let Thumb::Ready(image) = thumb
            && self.shown.draw(p, id, image, r)
        {
            return;
        }
        p.rbox(r, R_SMALL, look.blank(pal.page));
        let Some(item) = self.item(id) else { return };
        if matches!(thumb, Thumb::Loading) {
            return;
        }
        let icon = if item.recording {
            icons::VIDEO
        } else {
            icons::CAMERA
        };
        if item.missing {
            p.icon(icon, 20.0, r.cx(), r.cy() - 11.0, pal.faint);
            let line = Rect::new(r.x + 4.0, r.cy() + 5.0, r.w - 8.0, 18.0);
            p.text_center(Face::Ui, T_META, line, "Missing files", pal.muted);
        } else {
            p.icon(icon, 20.0, r.cx(), r.cy(), pal.faint);
        }
    }

    fn draw_band(&self, p: &mut Painter, look: &Look) {
        let pal = &look.pal;
        let (Some(Press::Band(band)), Some(to)) = (&self.press, self.pointer) else {
            return;
        };
        let (x, y) = self.origin();
        let from = (band.from.0 + x, band.from.1 + y);
        let r = Rect::new(
            from.0.min(to.0),
            from.1.min(to.1),
            (from.0 - to.0).abs(),
            (from.1 - to.1).abs(),
        );
        if r.w < 2.0 && r.h < 2.0 {
            return;
        }
        p.fill_a(r, pal.accent, 0.12);
        p.outline(r, 0.0, pal.accent);
    }

    // ---- Without tiles -----------------------------------------------------------------------

    /// The library while it is read: the page's rhythm, with nothing in it yet.
    fn draw_skeleton(&self, p: &mut Painter, look: &Look) {
        let pal = &look.pal;
        let shapes = [
            1.77, 1.58, 1.78, 0.8, 1.6, 1.57, 2.2, 0.8, 1.6, 1.33, 1.7, 1.55,
        ];
        let shapes: Vec<f32> = shapes.iter().copied().cycle().take(48).collect();
        let m = Measures {
            top: 8.0,
            ..self.measures
        };
        let grid = Rows::new(&shapes, None, &m);
        let c = look.blank(pal.page);
        let (x, y) = (self.body.x + self.frame.pad(), self.body.y);
        for t in grid
            .visible(0.0, self.body.h)
            .filter_map(|at| grid.tile(at))
        {
            let r = Rect::new(x + t.x, y + t.y, t.w, t.h);
            p.rbox(r, R_SMALL, c);
            let line = |under: f32, w: f32, h: f32| Rect::new(r.x + 1.0, r.bottom() + under, w, h);
            p.rbox(line(9.0, (r.w * 0.62).min(150.0), 9.0), 4.5, c);
            p.rbox(line(26.0, (r.w * 0.4).min(96.0), 8.0), 4.0, c);
        }
    }

    /// A search or a filter with nothing in it, or a library that cannot be read.
    fn draw_nothing(&self, p: &mut Painter, look: &Look) {
        let pal = &look.pal;
        let card = self.frame.card;
        let y = self.middle();
        let (icon, title, line) = if self.unreadable {
            let [title, line] = UNREADABLE;
            (glyph::WARN, title.to_owned(), line)
        } else if self.searching() {
            (
                glyph::SEARCH,
                format!("No capture matches “{}”", self.typed),
                "Search reads window titles, program names and dates.",
            )
        } else {
            let kind = self.view.filter;
            let what = match kind {
                Filter::All => "captures".into(),
                Filter::Starred | Filter::Annotated => {
                    format!("{} captures", filter_label(kind).to_lowercase())
                }
                _ => filter_label(kind).to_lowercase(),
            };
            let line = match kind {
                Filter::Starred => "Press S on a capture to keep it from cleaning.",
                Filter::Annotated => "Open a screenshot and draw on it.",
                _ => "",
            };
            let title = match &self.view.program {
                Some(_) => format!("No {what} from {}", self.title()),
                None => format!("No {what}"),
            };
            (kind_icon(kind), title, line)
        };
        dot(p, card.cx(), y - 44.0, 28.0, mix(pal.page, pal.text, 0.06));
        p.icon(icon, 24.0, card.cx(), y - 44.0, pal.muted);
        let room = card.w - 32.0;
        let title = p.elide(Face::Semibold, 16.0, &title, room);
        let at = |y: f32, h: f32| Rect::new(card.x, y, card.w, h);
        p.text_center(Face::Semibold, 16.0, at(y, 24.0), &title, pal.text);
        let line = p.elide(Face::Ui, T_BODY, line, room);
        p.text_center(Face::Ui, T_BODY, at(y + 28.0, 20.0), &line, pal.muted);
        for (part, label) in [(Part::Retry, RETRY), (Part::ClearSearch, CLEAR_SEARCH)] {
            if let Some(r) = self.rect(part) {
                let stand = self.stand(part);
                button::draw(p, pal, r, label, button::Kind::Secondary, stand);
            }
        }
    }

    fn draw_empty(&self, p: &mut Painter, look: &Look) {
        let pal = &look.pal;
        let card = self.frame.card;
        let at = self.empty_top();
        if let Some(cy) = at.logo {
            logo(p, card.cx(), cy, 72.0);
        }
        let line = |y: f32, h: f32| Rect::new(card.x, y, card.w, h);
        let y = at.words;
        p.text_center(
            Face::Semibold,
            T_TITLE,
            line(y + 92.0, 28.0),
            "Nothing captured yet",
            pal.text,
        );
        let waits = if self.keys.is_empty() {
            "mdcap waits in the tray."
        } else {
            "mdcap waits in the tray. These keys work anywhere:"
        };
        p.text_center(Face::Ui, T_BODY, line(y + 124.0, 20.0), waits, pal.muted);
        // The caps end at one line, what they do begins after it.
        let axis = card.cx() - 44.0;
        for (i, key) in self.keys.iter().enumerate() {
            let cy = at.keys + i as f32 * 34.0;
            let caps: Vec<&str> = key.caps.iter().map(String::as_str).collect();
            let w = keycaps_w(p, &caps);
            keycaps(p, look, axis - w, cy, &caps, pal.page);
            let room = card.right() - axis - 32.0;
            p.text(Face::Ui, T_BODY, axis + 16.0, cy, &key.does, pal.text, room);
        }
        for (part, icon, label, kind) in [
            (
                Part::NewScreenshot,
                icons::CAMERA,
                "New screenshot",
                button::Kind::Primary,
            ),
            (
                Part::Record,
                icons::VIDEO,
                "Record",
                button::Kind::Secondary,
            ),
        ] {
            if let Some(r) = self.rect(part) {
                button::draw_with_icon(p, pal, r, Some(icon), label, kind, self.stand(part));
            }
        }
        if let Some(y) = at.foot {
            let words = "Change the keys in Settings.";
            p.text_center(Face::Ui, T_META, line(y, 18.0), words, pal.muted);
        }
    }
}

/// "20 GB" for a round limit, which was typed as a whole number.
fn whole(limit: &str) -> String {
    limit.replacen(".0 ", " ", 1)
}

fn kind_icon(kind: Filter) -> &'static str {
    match kind {
        Filter::All => icons::APPS,
        Filter::Screenshots => icons::CAMERA,
        Filter::Recordings => icons::VIDEO,
        Filter::Starred => icons::STAR,
        Filter::Annotated => icons::PEN_MARK,
    }
}

/// One line of a tile, with the words a search found on the toolkit's find colour. A match the
/// line has no room for is not marked.
fn marked(
    p: &mut Painter,
    look: &Look,
    size: f32,
    (x, cy, room): (f32, f32, f32),
    text: &str,
    ink: Rgb,
    marks: &[std::ops::Range<usize>],
) {
    let pal = &look.pal;
    if !marks.is_empty() {
        let whole = p.measure(Face::Ui, size, text) <= room;
        let c = mix(pal.page, pal.find_mark, if pal.dark { 0.45 } else { 0.55 });
        for mark in marks {
            let (Some(before), Some(word)) = (text.get(..mark.start), text.get(mark.clone()))
            else {
                continue;
            };
            let from = p.measure(Face::Ui, size, before);
            let w = p.measure(Face::Ui, size, word);
            // An elided line ends in "…", which takes the place of its last letters.
            if from + w <= if whole { room + 0.5 } else { room - size } {
                let r = Rect::new(x + from - 1.0, cy - size * 0.72, w + 2.0, size * 1.44);
                p.rbox(r, 2.0, c);
            }
        }
    }
    p.text(Face::Ui, size, x, cy, text, ink, room);
}
