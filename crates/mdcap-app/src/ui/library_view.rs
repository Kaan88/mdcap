//! The Library view: the page of `grid.rs` in the window. It gives the page the library's
//! captures, passes it the pointer and the keys and does what it asks for. What takes captures
//! out is in `outgoing.rs`; stars and deletions are in `removal.rs`.

use super::*;
use grid::{Action, Anchor, KeyLine, Page, Pick, Region, Storage, Thumb, entry};
use mdcap_model::{
    grid::{
        Item,
        days::Date,
        find::{self, Found},
    },
    keytable::{Mode, Row},
};
use mdshared_app::watch::FileWatcher;
use mdshared_ui::{
    a11y::{
        self,
        accesskit::{self, ActionRequest, NodeId},
    },
    anim::Animator,
    cursor::Cursor,
    keys::Mods,
    submenu::Outcome,
};
use std::collections::{HashMap, HashSet};

const LIBRARY_TIP: &str = "library tip";
const JOURNAL_CHANGED: &str = "library changed";
/// How long the journal must rest before it is read again: a capture appends several records.
const SETTLE: Duration = Duration::from_millis(250);

/// What the workers of the Library view report.
pub(super) enum Note {
    /// Another process wrote to the journal.
    Journal,
    /// What the captures' folders hold.
    Sizes(Vec<(CaptureId, entry::OnDisk)>),
    Taken(outgoing::Taken),
    Starred(Result<(), String>),
    Deleted(mdcap_library::retention::Removal),
}

/// Where the person was when a search began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    Capture,
    /// Settings, over the Library or a capture.
    Settings {
        library: bool,
    },
}

/// The state of the Library view, and what of it goes on in the others: a deletion that can
/// still be undone, and the toasts.
pub(super) struct Library {
    pub page: Page,
    menu: Option<Menu<Pick>>,
    tip: Tooltip<grid::Part>,
    /// What each capture's folder holds, as far as it was looked at.
    sizes: HashMap<CaptureId, entry::OnDisk>,
    measuring: bool,
    /// Captures that changed while the folders were being looked at: they are looked at again.
    changed: HashSet<CaptureId>,
    watch: Option<FileWatcher>,
    came_from: Option<Origin>,
    /// The capture opened from the page: coming back finds the page as it was left.
    opened: Option<CaptureId>,
    pub removal: removal::Removals,
    pub toasts: removal::Toasts,
    /// Captures are being taken out, and the window was asked to close meanwhile.
    pub taking: bool,
    pub close_after: bool,
    /// What was asked for meanwhile; the last one counts.
    pub take_next: Option<(grid::Command, Vec<CaptureId>)>,
}

impl Library {
    pub fn new() -> Self {
        Self {
            page: Page::new(today()),
            menu: None,
            tip: Tooltip::new(),
            sizes: HashMap::new(),
            measuring: false,
            changed: HashSet::new(),
            watch: None,
            came_from: None,
            opened: None,
            removal: removal::Removals::new(),
            toasts: removal::Toasts::new(),
            taking: false,
            close_after: false,
            take_next: None,
        }
    }
}

/// Today in the user's own time zone.
fn today() -> Date {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let now = mdcap_library::local_fields(now.as_millis() as u64).unwrap_or_default();
    Date::new(now.year as i32, now.month, now.day)
}

/// What a search finds: the one place another way of searching takes over.
fn search(items: &[Item], today: Date, query: &str) -> Option<Vec<Found>> {
    find::find(items, today, query)
}

/// The keys the empty library names: the first two that select, and the one that records.
fn key_lines(keys: &[Row]) -> Vec<KeyLine> {
    let line = |row: &Row, does: &str| KeyLine {
        caps: row.key.display().into_iter().map(Into::into).collect(),
        does: does.into(),
    };
    let mut lines = Vec::new();
    let mut select = keys.iter().filter(|row| row.mode == Mode::Select);
    if let Some(row) = select.next() {
        lines.push(line(row, "Select a region or a window"));
    }
    if let Some(row) = select.next() {
        let mut next = line(row, "The same");
        if next.caps == ["Win", "Shift", "S"] {
            next.does = "The same, on Windows\u{2019} own key".into();
        }
        lines.push(next);
    }
    if let Some(row) = keys.iter().find(|row| row.mode == Mode::Record) {
        lines.push(line(row, "Record a region"));
    }
    lines
}

impl Shell {
    // ---- What the page lists -----------------------------------------------------------------

    /// Watches the journal, so that a capture taken while the window is open appears in it.
    pub(super) fn watch_library(&mut self, cx: &Cx<'_, Msg>) {
        let Ok(root) = &self.root else { return };
        let proxy = cx.proxy();
        self.library.watch = FileWatcher::new(move || {
            proxy.send(Msg::Library(Note::Journal));
        });
        if let Some(watch) = &mut self.library.watch {
            watch.set_files([root.join("journal.txt").as_path()]);
        }
    }

    /// Before a snapshot replaces the one there is: which folders have to be looked at again.
    pub(super) fn before_snapshot(&mut self, entries: &[mdcap_library::HistoryEntry]) {
        let library = &mut self.library;
        let mut sizes = HashMap::with_capacity(entries.len());
        for entry in entries {
            let id = entry.capture.id;
            let same = self
                .history
                .entry(id)
                .is_some_and(|old| old.same_picture(entry));
            match library.sizes.remove(&id) {
                Some(size) if same => {
                    sizes.insert(id, size);
                }
                _ if library.measuring => {
                    library.changed.insert(id);
                }
                _ => {}
            }
        }
        library.sizes = sizes;
    }

    /// Looks at the folders of captures whose size is not known, on a worker.
    pub(super) fn measure_captures(&mut self, cx: &Cx<'_, Msg>) {
        if self.library.measuring {
            return;
        }
        let unknown: Vec<_> = self
            .history
            .entries
            .iter()
            .filter(|entry| !self.library.sizes.contains_key(&entry.capture.id))
            .map(|entry| (entry.capture.id, entry.directory.clone()))
            .collect();
        if unknown.is_empty() {
            return;
        }
        self.library.measuring = true;
        self.library.changed.clear();
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let sizes = unknown
                .into_iter()
                // A folder that cannot be read counts as empty; its thumbnail says the rest.
                .map(|(id, dir)| (id, entry::on_disk(dir.as_deref()).unwrap_or_default()))
                .collect();
            proxy.send(Msg::Library(Note::Sizes(sizes)));
        }));
    }

    /// Gives the page the library as the window has it now.
    pub(super) fn list_captures(&mut self) {
        if !self.history.has_snapshot {
            return;
        }
        let sizes = &self.library.sizes;
        let items: Vec<Item> = self
            .history
            .entries
            .iter()
            .map(|entry| {
                let size = sizes.get(&entry.capture.id).copied();
                entry::item(entry, size.unwrap_or_default())
            })
            .collect();
        let known = items.iter().all(|item| sizes.contains_key(&item.id));
        let bytes = known.then(|| items.iter().map(|item| item.bytes).sum());
        let limits = self.settings.cleaning();
        let page = &mut self.library.page;
        page.set_items(items, today());
        page.set_damaged(self.history.damaged != 0 && !self.repairing);
        page.set_storage(Storage {
            bytes,
            limit: limits.map(|l| l.max_bytes).filter(|&bytes| bytes != 0),
            rule: limits
                .map(|l| l.max_age_days)
                .filter(|&days| days != 0)
                .map(|days| match days {
                    1 => "Cleans after a day".into(),
                    days => format!("Cleans after {days} days"),
                }),
        });
        page.set_keys(key_lines(self.settings.settings.keys.rows()));
        self.find_captures();
    }

    /// Shows what the search field asks for.
    fn find_captures(&mut self) {
        let query = self.search.text();
        let page = &mut self.library.page;
        let found = search(page.items(), page.today(), query);
        page.set_results(query, found);
    }

    pub(super) fn library_note(&mut self, cx: &mut Cx<'_, Msg>, note: Note) {
        match note {
            Note::Journal => {
                if let Some(watch) = &self.library.watch {
                    watch.woken();
                }
                cx.timer_at(JOURNAL_CHANGED, Instant::now() + SETTLE);
                return;
            }
            Note::Sizes(sizes) => {
                let library = &mut self.library;
                library.measuring = false;
                let changed = std::mem::take(&mut library.changed);
                let sizes = sizes.into_iter().filter(|(id, _)| !changed.contains(id));
                library.sizes.extend(sizes);
                self.list_captures();
                self.measure_captures(cx);
            }
            Note::Taken(taken) => self.taken(cx, taken),
            Note::Starred(result) => {
                if let Err(error) = result {
                    self.output_error = Some(format!("The star could not be saved: {error}"));
                }
                self.refresh_history(cx);
            }
            Note::Deleted(removal) => self.deleted(cx, removal),
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    pub(super) fn library_timer(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        match name {
            LIBRARY_TIP => {
                if self.library.tip.tick(Instant::now()) {
                    cx.request_redraw_all();
                }
            }
            // A window nobody sees reads the library when it comes back.
            JOURNAL_CHANGED if !cx.hidden() && !self.closing.requested => {
                let current = self
                    .root
                    .as_ref()
                    .is_ok_and(|root| self.history.unchanged(mdcap_library::journal_stamp(root)));
                if !current {
                    self.refresh_history(cx);
                }
            }
            _ => self.removal_timer(cx, name),
        }
    }

    /// The day may have changed since the captures were listed.
    pub(super) fn library_day(&mut self) {
        if self.library.page.today() != today() {
            self.list_captures();
        }
    }

    // ---- Coming and going --------------------------------------------------------------------

    /// Before the Library shows: a page left for one of its captures is as it was; any other
    /// has the keyboard's place on the open capture.
    pub(super) fn enter_library(&mut self, cx: &mut Cx<'_, Msg>) {
        let Some(id) = self.id.filter(|&id| self.library.opened != Some(id)) else {
            return;
        };
        self.library.opened = Some(id);
        // Its place is worked out for the window as it is now.
        let ((w, h), scale) = (cx.size(), cx.scale());
        if let Some(gfx) = cx.gfx() {
            let mut bitmap = Bitmap::new(1, 1);
            let p = &mut Painter::new(&mut bitmap, gfx, scale);
            self.library.page.layout(p, w, h);
        }
        self.library.page.look_at(id);
    }

    /// The words searched for changed: the Library shows what they find, from whatever view.
    pub(super) fn search_changed(&mut self, cx: &mut Cx<'_, Msg>) {
        let view = self.view();
        if view != View::Library {
            if self.search.text().trim().is_empty() {
                return;
            }
            self.library.came_from = Some(if view == View::Settings {
                Origin::Settings {
                    library: self.in_library,
                }
            } else {
                Origin::Capture
            });
            self.rest_capture(cx);
            self.settings.leave();
            self.in_library = true;
            self.view_changed(cx);
        }
        self.find_captures();
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// Clears the search and goes back to where it began. False when there was none.
    pub(super) fn end_search(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        let origin = self.library.came_from.take();
        if self.search.is_empty() && origin.is_none() {
            return false;
        }
        self.search.clear();
        self.focus_search(cx, false);
        self.find_captures();
        match origin {
            Some(Origin::Settings { library }) => {
                self.in_library = library;
                self.open_settings(cx);
            }
            Some(Origin::Capture) if self.id.is_some() => {
                self.in_library = false;
                self.view_changed(cx);
            }
            _ => self.view_changed(cx),
        }
        true
    }

    /// The capture view took over: a search that led there no longer leads back.
    pub(super) fn forget_origin(&mut self) {
        self.library.came_from = None;
    }

    // ---- Events ------------------------------------------------------------------------------

    /// Gives an event to the Library view. The shell and the info bars had it first.
    pub(super) fn library_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) {
        let mods = cx.mods();
        let page = &mut self.library.page;
        let reply = match event {
            Event::PointerMove { x, y } => {
                let reply = page.pointer_moved(*x, *y);
                if page.grabs() {
                    cx.set_cursor(Cursor::Grab);
                }
                self.library_tip(cx, (*x, *y));
                return self.library_reply(cx, reply, false);
            }
            Event::PointerLeave => {
                self.library.tip.hide();
                let reply = self.library.page.pointer_left();
                return self.library_reply(cx, reply, false);
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => {
                let reply = page.pressed(*x, *y, *clicks, mods);
                self.library.tip.press(self.library.page.under());
                reply
            }
            Event::Press {
                x,
                y,
                button: Button::Right,
                ..
            } => page.context_pressed(*x, *y),
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => page.released(*x, *y),
            Event::PressLost {
                button: Button::Left,
            } => {
                page.press_ended();
                cx.request_redraw_all();
                return;
            }
            Event::Wheel { dy, .. } if *dy != 0. => {
                self.library.tip.hide();
                let reply = self.library.page.wheel(*dy);
                return self.library_reply(cx, reply, false);
            }
            Event::MenuKey { .. } => page.menu_key(),
            Event::Key(k) => {
                self.library.tip.hide();
                return self.library_key(cx, k);
            }
            Event::Focus(false) | Event::Resize { .. } | Event::Scale(_) => {
                self.library.tip.hide();
                cx.request_redraw_all();
                return;
            }
            _ => return,
        };
        self.library_reply(cx, reply, true);
    }

    fn library_tip(&mut self, cx: &mut Cx<'_, Msg>, at: (f32, f32)) {
        let over = self.library.page.tip();
        let tip = &mut self.library.tip;
        if tip.hover_at(Instant::now(), over, at) {
            cx.request_redraw_all();
        }
        if let Some(due) = tip.deadline() {
            cx.timer_at(LIBRARY_TIP, due);
        }
    }

    fn library_key(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) {
        let Some(name) = &k.name else { return };
        let plain = !k.mods.ctrl && !k.mods.alt;
        let page = &mut self.library.page;
        match name {
            KeyName::F(6) if plain => return self.next_region(cx, k.mods.shift),
            KeyName::Tab if plain => {
                if page.tab(k.mods.shift) {
                    cx.accessibility_changed();
                    cx.request_redraw_all();
                } else {
                    self.next_region(cx, k.mods.shift);
                }
                return;
            }
            KeyName::F(10) if plain && k.mods.shift => {
                let reply = page.menu_key();
                return self.library_reply(cx, reply, true);
            }
            KeyName::Char('z') if k.mods.ctrl && !k.mods.shift && !k.mods.alt => {
                return self.undo_delete(cx);
            }
            // A held key moves on, but does nothing twice.
            KeyName::Enter | KeyName::Space | KeyName::Delete | KeyName::Char(_) if k.repeat => {
                return;
            }
            _ => {}
        }
        let mods = Mods { ..k.mods };
        let reply = page.key(name, mods);
        self.library_reply(cx, reply, true);
    }

    /// `F6` and the ends of `Tab`: the search field, then the page's areas, round and round.
    fn next_region(&mut self, cx: &mut Cx<'_, Msg>, back: bool) {
        let regions = self.library.page.regions();
        let at = regions
            .iter()
            .position(|&region| region == self.library.page.region());
        let next = match (at, back) {
            _ if self.search_focused && back => regions.last().copied(),
            _ if self.search_focused => regions.first().copied(),
            (Some(at), false) => regions.get(at + 1).copied(),
            (Some(at), true) => at.checked_sub(1).map(|at| regions[at]),
            (None, _) => regions.first().copied(),
        };
        self.go_to_region(cx, next);
    }

    fn go_to_region(&mut self, cx: &mut Cx<'_, Msg>, region: Option<Region>) {
        self.focus_search(cx, region.is_none());
        match region {
            Some(region) => self.library.page.enter(region),
            None => self.library.page.blur(),
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// A key the search field has no use for, while the Library shows. Whether it was the page's.
    pub(super) fn leave_search(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) -> bool {
        if self.view() != View::Library || k.mods.ctrl || k.mods.alt {
            return false;
        }
        match k.name {
            Some(KeyName::Down | KeyName::Enter) => self.go_to_region(cx, Some(Region::Tiles)),
            Some(KeyName::Tab | KeyName::F(6)) => self.next_region(cx, k.mods.shift),
            _ => return false,
        }
        true
    }

    /// Draws again after what the page made of an event, and does what it asks for.
    fn library_reply(&mut self, cx: &mut Cx<'_, Msg>, reply: grid::Reply, told: bool) {
        if reply.used {
            cx.request_redraw_all();
            if told {
                cx.accessibility_changed();
            }
        }
        if let Some(action) = reply.action {
            self.library_action(cx, action);
        }
    }

    fn library_action(&mut self, cx: &mut Cx<'_, Msg>, action: Action) {
        if self.closing.requested {
            return;
        }
        match action {
            Action::Open(id) => {
                self.library.opened = Some(id);
                self.show_capture(cx, id);
            }
            Action::Do(command, ids) => self.take_out(cx, command, ids),
            Action::DragOut(ids) => self.drag_out(cx, ids),
            Action::Star(ids, on) => self.star_captures(cx, ids, on),
            Action::Menu(menu, anchor) => self.open_page_menu(cx, menu, anchor),
            Action::FocusSearch => self.focus_search(cx, true),
            Action::ClearSearch => {
                self.end_search(cx);
            }
            Action::StorageSettings => self.open_settings(cx),
            Action::NewScreenshot => self.ask_capture(cx, Ask::Region),
            Action::Record => self.ask_capture(cx, Ask::Record),
            Action::Repair => {
                self.repair_library(cx);
                self.list_captures();
                cx.request_redraw_all();
            }
        }
    }

    // ---- The page's menus --------------------------------------------------------------------

    fn open_page_menu(&mut self, cx: &mut Cx<'_, Msg>, which: grid::Menu, anchor: Anchor) {
        let rows = self.library.page.menu(which);
        if rows.is_empty() {
            return;
        }
        let mut menu = match anchor {
            Anchor::Point(x, y) => Menu::new_marked(rows, x, y, false),
            Anchor::Under(r, right) => {
                let below = Rect::new(r.x, r.y, r.w, r.h + 4.);
                let x = if right { below.right() } else { below.x };
                Menu::new_marked(rows, x, below.bottom(), right).around(below)
            }
        };
        menu.set_high_contrast(self.look.high_contrast);
        self.library.menu = Some(menu);
        self.library.page.set_open(Some(which));
        self.library.tip.hide();
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    fn close_page_menu(&mut self, cx: &mut Cx<'_, Msg>) {
        self.library.menu = None;
        self.library.page.set_open(None);
        self.library.page.press_ended();
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// Gives an event to the open menu of the page.
    pub(super) fn page_menu_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let Some(menu) = &mut self.library.menu else {
            return false;
        };
        let Some(outcome) = capture_menu::route(menu, event, self.pointer) else {
            // The window changed under it, or lost the keyboard.
            if matches!(
                event,
                Event::Focus(false) | Event::Resize { .. } | Event::Scale(_)
            ) {
                self.close_page_menu(cx);
            }
            return false;
        };
        match outcome {
            Outcome::Chosen(pick) => {
                self.close_page_menu(cx);
                self.pick(cx, pick);
            }
            Outcome::Close => self.close_page_menu(cx),
            Outcome::Outside => {
                self.close_page_menu(cx);
                // Another right click asks for another menu.
                return !matches!(
                    event,
                    Event::Press {
                        button: Button::Right,
                        ..
                    }
                );
            }
            Outcome::Changed => cx.request_redraw_all(),
            _ => {}
        }
        true
    }

    fn pick(&mut self, cx: &mut Cx<'_, Msg>, pick: Pick) {
        if let Some(action) = self.library.page.pick(pick) {
            self.library_action(cx, action);
        }
    }

    // ---- Drawing and the screen reader -------------------------------------------------------

    /// Draws the Library view: the list on the chrome, the header and the captures on the card.
    pub(super) fn draw_library(
        &mut self,
        p: &mut Painter,
        anim: &mut Animator,
        window: (f32, f32),
    ) {
        let history = &self.history;
        let page = &mut self.library.page;
        page.set_room(self.notices.room());
        page.set_high_contrast(self.look.high_contrast);
        page.draw(p, &self.look.pal, anim, window, &mut |want| match history
            .thumbnails
            .state(want.id)
        {
            thumbnails::State::Ready(made) => Thumb::Ready(Arc::clone(&made.image)),
            thumbnails::State::Coming => Thumb::Loading,
            thumbnails::State::Failed => Thumb::Failed,
        });
    }

    /// Draws what floats over the Library view: its tip and its open menu.
    pub(super) fn draw_over_library(&mut self, p: &mut Painter, (w, h): (f32, f32)) {
        let pal = &self.look.pal;
        if let Some(menu) = &mut self.library.menu {
            menu.draw_in(p, pal, Rect::new(0., 0., w, h));
        } else if let Some(tip) = self.library.tip.shown() {
            let bubble = mdshared_ui::overlay::Bubble::tip(p, &tip.text, tip.anchor, w, h);
            bubble.draw(p, pal);
        }
    }

    /// The pointer went from the page onto something over it, or another view opened.
    pub(super) fn leave_page(&mut self, cx: &mut Cx<'_, Msg>) {
        self.library.tip.hide();
        if self.library.page.pointer_left().used {
            cx.request_redraw_all();
        }
    }

    /// Adds the page and its open menu to the tree. Returns their nodes and the one with the
    /// keyboard.
    pub(super) fn library_nodes(&self, tree: &mut a11y::Tree) -> (Vec<NodeId>, Option<NodeId>) {
        let page = &self.library.page;
        let mut nodes = page.accessible(tree);
        if let Some(menu) = &self.library.menu {
            for (i, item) in menu.items.iter().enumerate() {
                let author = menu_author(i);
                let id = a11y::id(&author);
                let mut node = a11y::button(&item.label, &author, menu.row_rect(i), false);
                if !item.enabled {
                    node.set_disabled();
                }
                tree.add(id, node);
                nodes.push(id);
            }
        }
        (nodes, page.accessible_focus())
    }

    /// A screen reader acted on something of the page. Whether it was the page's.
    pub(super) fn library_access(&mut self, cx: &mut Cx<'_, Msg>, request: &ActionRequest) -> bool {
        if self.view() != View::Library {
            return false;
        }
        let (target, click) = (
            request.target_node,
            request.action == accesskit::Action::Click,
        );
        if let Some(menu) = &self.library.menu {
            let at = (0..menu.items.len()).find(|&i| target == a11y::id(&menu_author(i)));
            if let Some(item) = at.map(|at| &menu.items[at]) {
                let pick = (click && item.enabled).then(|| item.id.clone());
                if let Some(pick) = pick {
                    self.close_page_menu(cx);
                    self.pick(cx, pick);
                }
                return true;
            }
        }
        let page = &mut self.library.page;
        let Some(part) = page.accessible_part(target) else {
            return false;
        };
        match part {
            grid::Part::Tile(at) if click => page.accessible_select(at),
            grid::Part::Tile(at) => page.accessible_look(at),
            _ if click => {
                if let Some(action) = page.act(part) {
                    self.library_action(cx, action);
                }
            }
            _ => {}
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
        true
    }
}

fn menu_author(row: usize) -> String {
    format!("library-menu-{row}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::keytable::KeyTable;

    #[test]
    fn the_empty_library_names_the_keys_that_are_set() {
        let lines = key_lines(KeyTable::defaults().rows());
        let caps: Vec<_> = lines.iter().map(|line| line.caps.join("+")).collect();
        assert_eq!(caps, ["PrtSc", "Win+Shift+S", "Win+Shift+R"]);
        assert!(lines[1].does.contains("Windows"));
        assert!(key_lines(&[]).is_empty());
    }
}
