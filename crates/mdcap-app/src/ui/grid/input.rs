//! The pointer and the keyboard on the library page.

use mdcap_model::grid::choice::Choice;
use mdcap_model::grid::filter::Filter;
use mdcap_model::grid::rows::Move;
use mdcap_model::ids::CaptureId;
use mdshared_ui::gfx::Rect;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::scroll::offset_for_thumb;

use super::{
    Action, Anchor, Band, Command, Menu, Page, Part, Press, Region, quick_actions, tick_rect,
};

/// What came of an event. The window draws again when it was `used`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Reply {
    pub used: bool,
    pub action: Option<Action>,
}

impl Reply {
    fn used() -> Reply {
        Reply {
            used: true,
            action: None,
        }
    }

    fn with(action: Option<Action>) -> Reply {
        Reply { used: true, action }
    }
}

/// How far a press moves before it is a drag.
const DRAG: f32 = 5.0;

impl Page {
    /// What lies under a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<Part> {
        if let Some((part, _)) = self.controls.iter().rev().find(|(_, r)| r.contains(x, y)) {
            return Some(*part);
        }
        // Under an open menu no tile is lit.
        if !self.body.contains(x, y) || self.reading || self.open.is_some() {
            return None;
        }
        if self.under_heading(y) {
            return None;
        }
        let (ox, oy) = self.origin();
        let at = self.grid.at(x - ox, y - oy)?;
        let r = self.tile_rect(at)?;
        if tick_rect(r).inset(-4.0).contains(x, y) {
            return Some(Part::Tick(at));
        }
        let missing = self.listed_item(at).is_some_and(|item| item.missing);
        let quick = quick_actions(r, at)
            .into_iter()
            .filter(|(part, _)| !(missing && matches!(part, Part::TileCopy(_))))
            .find(|(_, q)| q.contains(x, y));
        Some(quick.map_or(Part::Tile(at), |(part, _)| part))
    }

    /// Whether a day's heading that sticks to the top covers this height.
    fn under_heading(&self, y: f32) -> bool {
        self.grid
            .sections(self.offset, self.offset + 1.0)
            .next()
            .is_some_and(|(_, section)| {
                section.y < self.offset
                    && y < self.body.y + self.measures.heading
                    && y < self.body.y - self.offset + section.end
            })
    }

    pub fn pointer_moved(&mut self, x: f32, y: f32) -> Reply {
        self.pointer = Some((x, y));
        let far = (x - self.down.0).abs().max((y - self.down.1).abs()) >= DRAG;
        match &mut self.press {
            None => {
                let hot = self.hit(x, y);
                if hot == self.hot {
                    return Reply::default();
                }
                self.hot = hot;
                Reply::used()
            }
            Some(Press::Tile { .. } | Press::Part(Part::Drag)) if !far => Reply::default(),
            Some(Press::Tile { at, .. }) => {
                // Dragging a tile that is not selected takes that tile alone.
                let at = *at;
                self.press = Some(Press::Spent);
                let id = self.listed.get(at).copied();
                if id.is_some_and(|id| !self.choice.contains(id)) {
                    self.choice.only(&self.listed, at);
                }
                self.drag_out()
            }
            Some(Press::Part(Part::Drag)) => {
                self.press = Some(Press::Spent);
                self.drag_out()
            }
            Some(Press::Thumb(under)) => {
                let y = y - *under;
                self.drag_thumb(y);
                Reply::used()
            }
            Some(Press::Band(_)) => {
                self.follow_band();
                Reply::used()
            }
            Some(_) => Reply::used(),
        }
    }

    pub fn pointer_left(&mut self) -> Reply {
        if self.press.is_some() {
            return Reply::default();
        }
        self.pointer = None;
        Reply {
            used: self.hot.take().is_some(),
            action: None,
        }
    }

    fn drag_out(&self) -> Reply {
        let ids = self.present(self.selection());
        Reply::with((!ids.is_empty()).then_some(Action::DragOut(ids)))
    }

    /// The primary button went down; `clicks` counts quick presses at one place.
    pub fn pressed(&mut self, x: f32, y: f32, clicks: u32, mods: Mods) -> Reply {
        self.pointer = Some((x, y));
        self.down = (x, y);
        self.ring = false;
        let Some(part) = self.hit(x, y) else {
            return self.press_nothing(x, y, mods);
        };
        self.focus = None;
        match part {
            Part::Tile(at) => {
                if clicks == 2 && !mods.ctrl && !mods.shift {
                    self.press = Some(Press::Spent);
                    return Reply::with(self.open(at));
                }
                let id = self.listed.get(at).copied();
                let held = id.is_some_and(|id| self.choice.contains(id));
                // A press on one of several keeps them all, for a drag; letting go selects it.
                let alone = held && !mods.ctrl && !mods.shift;
                if !alone {
                    self.choice.click(&self.listed, at, mods.ctrl, mods.shift);
                }
                self.goal = None;
                self.press = Some(Press::Tile { at, alone });
            }
            Part::Tick(at) => {
                if mods.shift {
                    self.choice.click(&self.listed, at, true, true);
                } else {
                    self.choice.toggle(&self.listed, at);
                }
                self.press = Some(Press::Spent);
            }
            Part::Scrollbar => {
                if let Some((_, thumb)) = self.scrollbar() {
                    let under = if y >= thumb.y && y <= thumb.bottom() {
                        y - thumb.y
                    } else {
                        // A press beside the thumb brings it under the pointer.
                        thumb.h / 2.0
                    };
                    self.press = Some(Press::Thumb(under));
                    self.drag_thumb(y - under);
                }
            }
            // A menu opens at the press.
            Part::Title | Part::Sort | Part::More | Part::MorePrograms | Part::TileMore(_) => {
                self.press = Some(Press::Spent);
                return Reply::with(self.act(part));
            }
            _ => self.press = Some(Press::Part(part)),
        }
        Reply::used()
    }

    fn press_nothing(&mut self, x: f32, y: f32, mods: Mods) -> Reply {
        if !self.body.contains(x, y) || self.listed.is_empty() {
            return Reply::default();
        }
        self.focus = None;
        if !mods.ctrl && !mods.shift {
            self.choice.clear();
        }
        let (ox, oy) = self.origin();
        self.press = Some(Press::Band(Band {
            from: (x - ox, y - oy),
            before: self.choice.clone(),
        }));
        Reply::used()
    }

    pub fn released(&mut self, x: f32, y: f32) -> Reply {
        self.pointer = Some((x, y));
        let Some(press) = self.press.take() else {
            return Reply::default();
        };
        self.hot = self.hit(x, y);
        match press {
            Press::Part(part) if self.hot == Some(part) => Reply::with(self.act(part)),
            Press::Tile {
                at, alone: true, ..
            } => {
                self.choice.only(&self.listed, at);
                Reply::used()
            }
            _ => Reply::used(),
        }
    }

    /// The secondary button went down: the capture menu for the tile under it.
    pub fn context_pressed(&mut self, x: f32, y: f32) -> Reply {
        self.pointer = Some((x, y));
        self.ring = false;
        let Some(at) = self.hit(x, y).and_then(Part::tile) else {
            return Reply::default();
        };
        self.focus = None;
        self.choice.context(&self.listed, at);
        Reply::with(Some(Action::Menu(Menu::Capture, Anchor::Point(x, y))))
    }

    /// The press was taken away: a drag that Windows ran, or a menu, ended it.
    pub fn press_ended(&mut self) {
        self.press = None;
    }

    /// The wheel over the page; `dy` is the toolkit's, positive when the content moves down.
    pub fn wheel(&mut self, dy: f32) -> Reply {
        let over = self.pointer.is_some_and(|(x, y)| self.body.contains(x, y));
        Reply {
            used: over && self.scroll.scroll_by(-dy, self.grid.height(), self.body.h),
            action: None,
        }
    }

    fn drag_thumb(&mut self, y: f32) {
        if let Some((track, thumb)) = self.scrollbar() {
            let (content, view) = (self.grid.height(), self.body.h);
            let to = offset_for_thumb(track, thumb.h, y, content, view);
            self.scroll.jump_to(to, content, view);
        }
    }

    /// The rubber band selects what it touches now, and scrolls the grid when it is pulled over
    /// an edge. Each frame calls this, so it goes on while the pointer rests there: it returns
    /// whether it scrolled and wants another.
    pub(super) fn follow_band(&mut self) -> bool {
        let (Some(Press::Band(band)), Some((x, y))) = (&self.press, self.pointer) else {
            return false;
        };
        let (ox, oy) = self.origin();
        let to = (x - ox, y - oy);
        let near = (to.0 - band.from.0).abs().max((to.1 - band.from.1).abs());
        if near < 2.0 {
            return false;
        }
        let over = self.grid.band(band.from, to);
        self.choice.band(&self.listed, &band.before, &over);
        let beyond = (y - self.body.bottom()).max(0.0) - (self.body.y - y).max(0.0);
        let step = beyond.clamp(-40.0, 40.0);
        step != 0.0 && self.scroll.scroll_by(step, self.grid.height(), self.body.h)
    }

    fn open(&self, at: usize) -> Option<Action> {
        let item = self.listed_item(at)?;
        (!item.missing).then_some(Action::Open(item.id))
    }

    /// Does what a control is for.
    pub fn act(&mut self, part: Part) -> Option<Action> {
        let under = |page: &Page, menu, right| {
            let r = page.rect(part)?;
            Some(Action::Menu(menu, Anchor::Under(r, right)))
        };
        let one = |page: &Page, at: usize| page.listed.get(at).copied().map(|id| vec![id]);
        match part {
            Part::Kind(kind) => {
                self.set_filter(Filter {
                    kind,
                    program: None,
                });
                None
            }
            Part::Program(at) => {
                let name = self.counts.programs.get(at)?.0.clone();
                // Pressed again it is let go, and the kind shows whole.
                let on = self.filter.program.as_ref() == Some(&name);
                self.set_filter(Filter {
                    kind: self.filter.kind,
                    program: (!on).then_some(name),
                });
                None
            }
            Part::MorePrograms => under(self, Menu::Programs, false),
            Part::Title => under(self, Menu::Filter, false),
            Part::Sort => under(self, Menu::Sort, true),
            Part::More => under(self, Menu::Capture, true),
            Part::Storage => Some(Action::StorageSettings),
            Part::Clear => {
                self.choice.clear();
                None
            }
            Part::Star => self.star(self.selection()),
            Part::Delete => self.command(Command::Delete, self.selection()),
            Part::SaveAs => self.command(Command::SaveAs, self.selection()),
            Part::Copy => self.command(Command::Copy, self.selection()),
            // By the keyboard or a click there is no drag; the drag chip then copies files.
            Part::Drag => self.command(Command::CopyFile, self.selection()),
            Part::Repair => Some(Action::Repair),
            Part::ClearSearch => Some(Action::ClearSearch),
            Part::NewScreenshot => Some(Action::NewScreenshot),
            Part::Record => Some(Action::Record),
            Part::Scrollbar => None,
            Part::Tile(at) => self.open(at),
            Part::Tick(at) => {
                self.choice.toggle(&self.listed, at);
                None
            }
            Part::TileCopy(at) => self.command(Command::Copy, one(self, at)?),
            Part::TileStar(at) => self.star(one(self, at)?),
            Part::TileMore(at) => {
                let r = quick_actions(self.tile_rect(at)?, at).first()?.1;
                self.choice.context(&self.listed, at);
                Some(Action::Menu(Menu::Capture, Anchor::Under(r, true)))
            }
        }
    }

    // ---- The keyboard ------------------------------------------------------------------------

    /// The areas the keyboard can be in now, in `F6`'s order.
    pub fn regions(&self) -> Vec<Region> {
        [Region::List, Region::Header, Region::Tiles]
            .into_iter()
            .filter(|&region| region == Region::Tiles || self.in_region(region).next().is_some())
            .collect()
    }

    /// Where the keyboard is.
    pub fn region(&self) -> Region {
        self.focus.map_or(Region::Tiles, region_of)
    }

    pub(super) fn in_region(&self, region: Region) -> impl Iterator<Item = Part> + '_ {
        self.controls
            .iter()
            .map(|(part, _)| *part)
            .filter(move |&part| part != Part::Scrollbar && region_of(part) == region)
    }

    /// Puts the keyboard into an area and shows where: the chosen row of the list, the first
    /// button of the header, the tile it was on.
    pub fn enter(&mut self, region: Region) {
        self.ring = true;
        self.focus = match region {
            Region::Tiles => {
                self.look_at_first();
                None
            }
            Region::Header => self.in_region(region).next(),
            Region::List => {
                let chosen = Part::Kind(self.filter.kind);
                let first = self.in_region(region).next();
                self.in_region(region)
                    .find(|&part| part == chosen)
                    .or(first)
            }
        };
    }

    fn look_at_first(&mut self) {
        if self.choice.cursor().is_none() {
            self.choice.look_at(&self.listed, 0);
        }
    }

    /// `Tab` within the area. Returns false at its end, when the window goes to the next one.
    pub fn tab(&mut self, back: bool) -> bool {
        self.ring = true;
        let Some(focus) = self.focus else {
            return false;
        };
        let parts: Vec<Part> = self.in_region(region_of(focus)).collect();
        let at = parts.iter().position(|&part| part == focus);
        let next = match (at, back) {
            (Some(at), false) => parts.get(at + 1),
            (Some(at), true) => at.checked_sub(1).and_then(|at| parts.get(at)),
            (None, _) => None,
        };
        if let Some(&next) = next {
            self.focus = Some(next);
        }
        next.is_some()
    }

    /// A key while the page has the keyboard and no menu is open.
    pub fn key(&mut self, key: &KeyName, mods: Mods) -> Reply {
        if let Some(focus) = self.focus
            && let Some(reply) = self.control_key(focus, key, mods)
        {
            return reply;
        }
        self.grid_key(key, mods)
    }

    fn control_key(&mut self, focus: Part, key: &KeyName, mods: Mods) -> Option<Reply> {
        if !mods.none() {
            return None;
        }
        match key {
            KeyName::Enter | KeyName::Space => {
                self.ring = true;
                let reply = Reply::with(self.act(focus));
                // What it did may have taken the button away.
                if !self.choice.is_empty() || matches!(region_of(focus), Region::List) {
                    return Some(reply);
                }
                self.focus = None;
                Some(reply)
            }
            KeyName::Up | KeyName::Down if region_of(focus) == Region::List => {
                self.tab(*key == KeyName::Up);
                Some(Reply::used())
            }
            KeyName::Left | KeyName::Right if region_of(focus) == Region::Header => {
                self.tab(*key == KeyName::Left);
                Some(Reply::used())
            }
            _ => None,
        }
    }

    fn grid_key(&mut self, key: &KeyName, mods: Mods) -> Reply {
        if mods.alt || mods.control {
            return Reply::default();
        }
        let go = match key {
            KeyName::Left => Some(Move::Left),
            KeyName::Right => Some(Move::Right),
            KeyName::Up => Some(Move::Up),
            KeyName::Down => Some(Move::Down),
            KeyName::Home => Some(Move::Home),
            KeyName::End => Some(Move::End),
            KeyName::PageUp => Some(Move::Page(-self.grid.page(self.body.h, &self.measures))),
            KeyName::PageDown => Some(Move::Page(self.grid.page(self.body.h, &self.measures))),
            _ => None,
        };
        if let Some(go) = go {
            return self.go(go, mods);
        }
        let acted = |page: &mut Page, command, action: fn(&Page, Command) -> Option<Action>| {
            let action = action(page, command);
            Reply {
                used: action.is_some(),
                action,
            }
        };
        let run = |page: &Page, command| page.command(command, page.acted());
        match (key, mods.ctrl, mods.shift) {
            (KeyName::Enter, false, false) => {
                let at = self.choice.cursor_place(&self.listed);
                let at = at.or_else(|| {
                    let first = self.selection().first().copied()?;
                    self.listed.iter().position(|&id| id == first)
                });
                let action = at.and_then(|at| self.open(at));
                Reply {
                    used: action.is_some(),
                    action,
                }
            }
            (KeyName::Space, _, false) => {
                self.ring = true;
                self.look_at_first();
                if let Some(at) = self.choice.cursor_place(&self.listed) {
                    self.choice.toggle(&self.listed, at);
                }
                Reply::used()
            }
            (KeyName::Escape, false, false) => {
                if self.press.take().is_some() || self.clear_selection() {
                    Reply::used()
                } else if self.query.is_some() {
                    Reply::with(Some(Action::ClearSearch))
                } else {
                    // The window goes back to where it came from.
                    Reply::default()
                }
            }
            (KeyName::Char('a'), true, false) => {
                self.choice.all(&self.listed);
                Reply::used()
            }
            (KeyName::Char('c'), true, false) => acted(self, Command::Copy, run),
            (KeyName::Char('c'), true, true) => acted(self, Command::CopyFile, run),
            (KeyName::Char('s'), true, false) => acted(self, Command::SaveAs, run),
            (KeyName::Char('p'), false, false) => acted(self, Command::Pin, run),
            (KeyName::Delete, false, false) => acted(self, Command::Delete, run),
            (KeyName::Char('s'), false, false) => {
                let action = self.star(self.acted());
                Reply {
                    used: action.is_some(),
                    action,
                }
            }
            (KeyName::Char('/'), false, _) => Reply::with(Some(Action::FocusSearch)),
            _ => Reply::default(),
        }
    }

    fn go(&mut self, go: Move, mods: Mods) -> Reply {
        self.ring = true;
        self.focus = None;
        let from = self.choice.cursor_place(&self.listed);
        let mut goal = self.goal;
        if let Some(at) = self.grid.step(from, go, &mut goal) {
            if mods.ctrl {
                self.choice.look_at(&self.listed, at);
            } else {
                self.choice.move_to(&self.listed, at, mods.shift);
            }
            self.goal = goal;
            self.reveal(at);
        }
        Reply::used()
    }

    /// The Menu key or `Shift+F10` (`mdshared_ui::keys::opens_context_menu`).
    pub fn menu_key(&mut self) -> Reply {
        self.ring = true;
        self.look_at_first();
        let Some(at) = self.choice.cursor_place(&self.listed) else {
            return Reply::default();
        };
        self.choice.context(&self.listed, at);
        self.reveal(at);
        let r = self.tile_rect(at).unwrap_or(self.body);
        // The tile may still be scrolling into view: the menu keeps to the page.
        let x = (r.x + r.w * 0.5).clamp(self.body.x, self.body.right());
        let y = (r.y + r.h * 0.5).clamp(self.body.y, self.body.bottom());
        Reply::with(Some(Action::Menu(Menu::Capture, Anchor::Point(x, y))))
    }

    /// The selection as it is, for a caller that wants to put it back after Undo.
    pub fn choice(&self) -> &Choice {
        &self.choice
    }

    /// The middle of a listed capture's picture.
    pub fn point(&self, id: CaptureId) -> (f32, f32) {
        let at = self.listed.iter().position(|&other| other == id);
        at.and_then(|at| self.tile_rect(at))
            .map_or((0.0, 0.0), |r| (r.cx(), r.cy()))
    }

    /// Where a part is, for a menu or a tip to hang from.
    pub fn place_of(&self, part: Part) -> Option<Rect> {
        match part {
            Part::Tile(at) => self.tile_rect(at),
            _ => self.rect(part),
        }
    }
}

pub(super) fn region_of(part: Part) -> Region {
    match part {
        Part::Kind(_) | Part::Program(_) | Part::MorePrograms | Part::Storage => Region::List,
        Part::Title
        | Part::Sort
        | Part::Clear
        | Part::Star
        | Part::Delete
        | Part::Drag
        | Part::SaveAs
        | Part::Copy
        | Part::More
        | Part::Repair
        // The buttons of a page without tiles.
        | Part::ClearSearch
        | Part::NewScreenshot
        | Part::Record => Region::Header,
        _ => Region::Tiles,
    }
}
