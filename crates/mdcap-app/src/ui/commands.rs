//! What can be done with a capture: one table of names, keys and icons, read by the menus, the
//! tooltips and the accessible names, so that a thing is called the same everywhere; and the
//! menus of the views that show one capture.
//!
//! A feature that is not in the program yet has no row here. Its place: text recognition ("Text",
//! `Ctrl+T`, `icons::TEXT_SCAN`) and "Copy text" after [`Command::Star`]; "Pin to the screen"
//! (`P`, `glyph::PIN`) before [`Command::ShowInFolder`]; further export formats after
//! [`Command::SaveAs`].

use super::{look::S1, parts::icons, *};
use crate::annotation::Command as Edit;
use bar::About;
use mdcap_draw::icons as tools;
use mdshared_ui::{
    a11y::{self, accesskit::NodeId},
    menu::{Item, MarkedItem},
    submenu::Outcome,
};
use notices::{Link, Said};
use viewer::Hit;

/// Something the user can ask for. [`Command::face`] is its row in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Star,
    DragOut,
    SaveAs,
    Copy,
    /// Writes what is kept of a recording to a file; while it does, gives that up.
    Export,
    CopyFile,
    CopyPath,
    CopyLink,
    ShowInFolder,
    ZoomOut,
    ZoomIn,
    Fit,
    ActualSize,
    Details,
    Delete,
    /// The menu of everything that has no button.
    More,
    /// Save the edits again after a failure.
    Retry,
    /// Give up the edits that could not be saved and load the capture as it is now.
    Discard,
}

/// How a command is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Face {
    pub label: &'static str,
    /// As a menu prints it; empty when it has none.
    pub key: &'static str,
    /// Empty when it has none.
    pub icon: &'static str,
}

impl Command {
    #[cfg(test)]
    const ALL: [Self; 18] = [
        Self::Star,
        Self::DragOut,
        Self::SaveAs,
        Self::Copy,
        Self::Export,
        Self::CopyFile,
        Self::CopyPath,
        Self::CopyLink,
        Self::ShowInFolder,
        Self::ZoomOut,
        Self::ZoomIn,
        Self::Fit,
        Self::ActualSize,
        Self::Details,
        Self::Delete,
        Self::More,
        Self::Retry,
        Self::Discard,
    ];

    pub fn face(self) -> Face {
        let (label, key, icon) = match self {
            Self::Star => ("Star", "S", icons::STAR),
            Self::DragOut => ("Drag out", "", tools::GRIP),
            Self::SaveAs => ("Save as\u{2026}", "Ctrl+S", glyph::SAVE_AS),
            Self::Copy => ("Copy", "Ctrl+C", glyph::COPY),
            Self::Export => ("Export", "", glyph::DOWNLOAD),
            Self::CopyFile => ("Copy as a file", "Ctrl+Shift+C", tools::COPY_FILE),
            Self::CopyPath => ("Copy path", "", ""),
            Self::CopyLink => ("Copy Markdown link", "", ""),
            Self::ShowInFolder => ("Show in the folder", "", glyph::FOLDER_OPEN),
            Self::ZoomOut => ("Zoom out", "Ctrl+\u{2212}", glyph::ZOOM_OUT),
            Self::ZoomIn => ("Zoom in", "Ctrl++", glyph::ZOOM),
            Self::Fit => ("Fit to the window", "Ctrl+0", tools::FIT),
            Self::ActualSize => ("Actual size", "Ctrl+1", ""),
            Self::Details => ("Details", "Alt+Enter", glyph::INFO),
            Self::Delete => ("Delete", "Del", glyph::DELETE),
            Self::More => ("More", "", glyph::MORE),
            Self::Retry => ("Try again", "", glyph::RELOAD),
            Self::Discard => ("Discard changes", "Ctrl+R", glyph::UNDO),
        };
        Face { label, key, icon }
    }

    /// The tooltip: the name and the key.
    pub fn tip(self) -> String {
        let Face { label, key, .. } = self.face();
        let label = label.trim_end_matches('\u{2026}');
        if key.is_empty() {
            label.into()
        } else {
            format!("{label}{}{key}", bar::DOT)
        }
    }

    /// Whether it takes the capture's picture out, which a view-only one does not allow.
    pub fn delivers(self) -> bool {
        matches!(
            self,
            Self::DragOut | Self::SaveAs | Self::Copy | Self::CopyFile
        )
    }

    /// Its row in a menu.
    fn row(self) -> Item<Pick> {
        let Face { label, key, icon } = self.face();
        Item::new(Pick::Do(self), label).hint(key).icon(icon)
    }

    /// Its part in a command bar, as an icon.
    pub fn part(self) -> bar::Part<Self> {
        let art = match self {
            Self::Star => bar::Art::Star(false),
            Self::DragOut => bar::Art::Drag,
            _ => bar::Art::Icon(self.face().icon),
        };
        bar::Part::new(self, art, self.face().label, self.tip())
    }

    /// Its part in a command bar, as a button with its word.
    pub fn button(self, kind: button::Kind, folds: bool) -> bar::Part<Self> {
        let Face { label, icon, .. } = self.face();
        let art = bar::Art::Button { icon, kind, folds };
        bar::Part::new(self, art, label, self.tip())
    }
}

/// A row of one of the menus here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pick {
    Do(Command),
    Edit(Edit),
    /// A row of the timeline's menu.
    Time(timeline::Control),
}

/// What a capture allows now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Can {
    /// Its picture may leave: Copy, Save as, Drag out.
    pub deliver: bool,
    /// It has a file outside the library, so it has a path worth copying.
    pub path: bool,
    pub starred: bool,
    pub recording: bool,
}

/// The words of the star's row.
fn star_row(starred: bool) -> Item<Pick> {
    let mut row = Command::Star.row();
    if starred {
        row.label = "Remove the star".into();
    }
    row
}

fn sharing(can: Can) -> Vec<MarkedItem<Pick>> {
    vec![
        Command::CopyFile.row().enabled(can.deliver).into(),
        Command::CopyPath.row().enabled(can.path).into(),
        Command::CopyLink.row().enabled(can.path).into(),
    ]
}

/// The bar's More menu: everything that is not worth a button.
pub(super) fn more_rows(can: Can) -> Vec<MarkedItem<Pick>> {
    let mut rows = sharing(can);
    rows.push(Command::ShowInFolder.row().sep().into());
    if !can.recording {
        rows.push(Command::Fit.row().sep().into());
        rows.push(Command::ActualSize.row().into());
    }
    rows.push(Command::Details.row().sep().into());
    rows.push(Command::Delete.row().sep().danger());
    rows
}

/// The menu of a thumbnail in the strip.
pub(super) fn thumb_rows(can: Can) -> Vec<MarkedItem<Pick>> {
    let mut rows = Vec::new();
    if !can.recording {
        rows.push(Command::Copy.row().enabled(can.deliver).into());
    }
    rows.extend(sharing(can));
    if !can.recording {
        rows.push(Command::SaveAs.row().enabled(can.deliver).sep().into());
    }
    rows.push(star_row(can.starred).sep().into());
    rows.push(Command::ShowInFolder.row().into());
    rows.push(Command::Delete.row().sep().danger());
    rows
}

/// The menu of the picture, with nothing selected on it.
pub(super) fn picture_rows(can: Can) -> Vec<MarkedItem<Pick>> {
    vec![
        Command::Copy.row().enabled(can.deliver).into(),
        Command::SaveAs.row().enabled(can.deliver).into(),
        Command::Fit.row().sep().into(),
        Command::ActualSize.row().into(),
    ]
}

/// The menu of the selected object.
pub(super) fn object_rows() -> Vec<MarkedItem<Pick>> {
    let row = |command, label: &str, key: &str, icon| {
        Item::new(Pick::Edit(command), label).hint(key).icon(icon)
    };
    vec![
        row(Edit::Duplicate, "Duplicate", "Ctrl+D", tools::DUPLICATE).into(),
        row(Edit::Backward, "Send backward", "[", tools::BACKWARD).into(),
        row(Edit::Forward, "Bring forward", "]", tools::FORWARD).into(),
        row(Edit::Delete, "Delete", "Del", glyph::DELETE)
            .sep()
            .danger(),
    ]
}

/// The menu of the dock's "More tools": what is behind it, as it is on the dock.
pub(super) fn tool_rows(
    behind: &[mdcap_draw::toolbar::Item<crate::annotation::DockKey>],
) -> Vec<MarkedItem<Pick>> {
    behind
        .iter()
        .filter_map(|item| {
            let crate::annotation::DockKey::Do(Edit::Tool(tool)) = item.key? else {
                return None;
            };
            let (icon, tip) = tool.face();
            let (label, key) = tip.split_once(bar::DOT).unwrap_or((tip, ""));
            // The colour picker's tip says more than a menu's key column holds.
            let key = key.split(',').next().unwrap_or_default();
            let row = Item::new(Pick::Edit(Edit::Tool(tool)), label);
            Some(row.hint(key).icon(icon).radio(item.on))
        })
        .collect()
}

/// An open menu of a view that shows one capture.
pub(super) struct Open {
    pub menu: Menu<Pick>,
    /// The capture its commands are for.
    pub on: Option<CaptureId>,
    /// The button it opened from, which stays lit.
    pub from: Option<Hit>,
}

/// What a key does to an open menu. Every key is the menu's while it is open.
pub(super) fn menu_key<T: Clone>(menu: &mut Menu<T>, key: &KeyPress) -> Outcome<T> {
    match key.name {
        Some(KeyName::Escape | KeyName::Tab) => Outcome::Close,
        Some(KeyName::Down) => {
            menu.step(true);
            Outcome::Changed
        }
        Some(KeyName::Up) => {
            menu.step(false);
            Outcome::Changed
        }
        Some(KeyName::Enter | KeyName::Space) if !key.repeat => {
            menu.chosen().map_or(Outcome::Nothing, Outcome::Chosen)
        }
        _ => Outcome::Nothing,
    }
}

/// What an event does to an open menu, wherever its rows came from. `None` for an event that is
/// not the menu's and must close it.
pub(super) fn menu_outcome<T: Clone>(
    menu: &mut Menu<T>,
    pointer: (f32, f32),
    event: &Event,
) -> Option<Outcome<T>> {
    let changed = |changed| {
        if changed {
            Outcome::Changed
        } else {
            Outcome::Nothing
        }
    };
    Some(match event {
        Event::PointerMove { x, y } => changed(menu.route_pointer(*x, *y).changed),
        Event::PointerLeave | Event::Release { .. } => Outcome::Nothing,
        Event::Press { x, y, .. } => menu.click(*x, *y),
        Event::Wheel { dy, .. } => changed(menu.route_wheel(pointer.0, pointer.1, *dy).changed),
        Event::Key(k) => menu_key(menu, k),
        _ => return None,
    })
}

/// Whether an event closes an open menu and goes on to the window.
pub(super) fn ends_menu(event: &Event) -> bool {
    matches!(
        event,
        Event::Focus(false) | Event::Resize { .. } | Event::Scale(_)
    )
}

impl Shell {
    /// Shows a menu for the capture `on`. `at` is a point, or with `under` the button it hangs
    /// from, aligned to its right edge.
    pub(super) fn show_menu(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        rows: Vec<MarkedItem<Pick>>,
        place: Place,
        from: Option<Hit>,
    ) {
        if rows.is_empty() {
            return;
        }
        let mut menu = match place {
            Place::At(x, y) => Menu::new_marked(rows, x, y, false),
            Place::Under(r) => {
                let r = Rect::new(r.x, r.y - S1, r.w, r.h + 2. * S1);
                Menu::new_marked(rows, r.right(), r.bottom(), true).around(r)
            }
            Place::Over(r) => {
                let r = Rect::new(r.x, r.y - S1, r.w, r.h + 2. * S1);
                Menu::new_marked(rows, r.x, r.y, false).around(r).above()
            }
        };
        menu.set_high_contrast(self.look.high_contrast);
        self.tip.hide();
        self.menu = Some(Open {
            menu,
            on: self.id,
            from,
        });
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    pub(super) fn close_command_menu(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.menu.take().is_some() {
            cx.accessibility_changed();
            cx.request_redraw_all();
        }
    }

    /// Gives an event to the open menu of the capture's view. While it is open the pointer, the
    /// wheel and the keyboard are its alone; a press outside only closes it.
    pub(super) fn command_menu_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let Some(open) = &mut self.menu else {
            return false;
        };
        if ends_menu(event) {
            self.close_command_menu(cx);
            return false;
        }
        let Some(outcome) = menu_outcome(&mut open.menu, self.pointer, event) else {
            return false;
        };
        match outcome {
            Outcome::Chosen(pick) => {
                let on = open.on;
                self.close_command_menu(cx);
                self.pick(cx, pick, on);
            }
            Outcome::Close | Outcome::Outside => self.close_command_menu(cx),
            Outcome::Changed => cx.request_redraw_all(),
            _ => {}
        }
        true
    }

    /// Does what a row stands for. A menu whose capture is no longer the open one does nothing.
    pub(super) fn pick(&mut self, cx: &mut Cx<'_, Msg>, pick: Pick, on: Option<CaptureId>) {
        if on != self.id && self.next_item != on {
            return;
        }
        match pick {
            Pick::Do(command) => self.run(cx, command),
            Pick::Edit(command) => self.edit(cx, command, false),
            Pick::Time(control) => self.control(cx, control),
        }
    }

    /// The rows of the open menu for a screen reader, each with its node's name.
    pub(super) fn menu_nodes(&self, tree: &mut a11y::Tree) -> Vec<NodeId> {
        let Some(open) = &self.menu else {
            return Vec::new();
        };
        let rows = open.menu.items.iter().enumerate();
        rows.map(|(i, item)| {
            let author = row_name(item.id);
            let id = a11y::id(&author);
            let r = open.menu.row_rect(i);
            tree.add(id, a11y::button(&item.label, &author, r, !item.enabled));
            id
        })
        .collect()
    }

    /// The row a screen reader pressed, by its node.
    pub(super) fn menu_row(&self, node: NodeId) -> Option<(Pick, Option<CaptureId>)> {
        let open = self.menu.as_ref()?;
        let mut rows = open.menu.items.iter().filter(|item| item.enabled);
        let row = rows.find(|item| a11y::id(&row_name(item.id)) == node)?;
        Some((row.id, open.on))
    }
}

impl Shell {
    /// Does what a command says to the open capture. A screenshot's view and picture are
    /// [`Shell::screenshot_command`]'s; the rest is the same for every capture.
    pub(super) fn run(&mut self, cx: &mut Cx<'_, Msg>, command: Command) {
        match command {
            Command::Star => {
                if let Some(entry) = self.current_entry() {
                    let (id, on) = (entry.capture.id, !entry.capture.starred);
                    self.star_captures(cx, vec![id], on);
                }
            }
            Command::Delete => {
                if let Some(id) = self.id {
                    self.delete_captures(cx, vec![id]);
                }
            }
            Command::Details => self.desk.details = !self.desk.details,
            Command::More => {
                let bar = self.capture_bar().map(|(bar, _)| bar);
                if let Some(r) = bar.and_then(|bar| bar.part(Command::More)) {
                    let rows = more_rows(self.can());
                    self.desk.details = false;
                    self.show_menu(cx, rows, Place::Under(r), Some(Hit::Do(Command::More)));
                }
            }
            Command::CopyPath | Command::CopyLink | Command::ShowInFolder => {
                self.point_at_file(cx, command);
            }
            Command::CopyFile | Command::DragOut if self.can().recording => {
                self.point_at_file(cx, command);
            }
            Command::Export => self.export(cx),
            command => self.screenshot_command(cx, command),
        }
        cx.request_redraw_all();
    }

    /// What is done with the file a capture has, off the window's thread: its folder may be on
    /// a drive that sleeps.
    fn point_at_file(&mut self, cx: &mut Cx<'_, Msg>, command: Command) {
        let Some(entry) = self.current_entry() else {
            return;
        };
        let file = deliver::file_of(Some(entry));
        // With no file of its own a screenshot is shown where the library keeps it.
        let folder = entry.directory.clone();
        let Some(path) = file.or(folder.filter(|_| command == Command::ShowInFolder)) else {
            return;
        };
        let title = About::of(entry, bar::today()).title;
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let missing = || format!("Copy failed: {} is not there any more.", path.display());
            let text = |text: &str, said: &str| {
                if !path.is_file() {
                    return Err(missing());
                }
                deliver::copy_text(text)
                    .map(|()| said.into())
                    .map_err(|error| format!("Copy failed: {error}"))
            };
            let result = match command {
                Command::CopyPath => text(&path.display().to_string(), "Copied the path"),
                Command::CopyLink => text(&markdown_link(&title, &path), "Copied the link"),
                Command::CopyFile | Command::DragOut if !path.is_file() => Err(missing()),
                // The program it was dropped on shows it.
                Command::DragOut => mdcap_capture::drag_file(&path)
                    .map(|()| String::new())
                    .map_err(|error| format!("Drag failed: {error}")),
                Command::CopyFile => crate::annotation::copy_file(&path)
                    .map(|()| "Copied as a file".into())
                    .map_err(|error| format!("Copy failed: {error}")),
                _ => deliver::show_in_folder(&path).map(|()| String::new()),
            };
            proxy.send(Msg::Said(result));
        }));
    }

    /// Says for a moment that something went well.
    pub(super) fn say(&mut self, cx: &mut Cx<'_, Msg>, text: impl Into<String>) {
        self.show_toast(cx, Said::new(text, cx.now()));
    }

    fn show_toast(&mut self, cx: &mut Cx<'_, Msg>, said: Said) {
        if let Some(until) = said.until {
            cx.timer_at(TOAST, until);
        }
        self.toast = Some(said);
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// Stars captures or takes their stars away. The stars show at once; the journal is written
    /// off the window's thread, and a failure takes them back and says why.
    pub(super) fn star_captures(&mut self, cx: &mut Cx<'_, Msg>, ids: Vec<CaptureId>, on: bool) {
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        self.library_error = None;
        self.history.mark_starred(&ids, on);
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let result = mdcap_library::star_all(&root, &ids, on);
            let failed = result.err().map(|error| {
                let what = if on { "starred" } else { "unstarred" };
                format!("Not {what}: {error}")
            });
            proxy.send(Msg::LibraryChanged(failed));
        }));
    }

    /// Deletes captures: they leave the window at once and the library when the time to undo
    /// it is over. The open one gives its place to the next.
    pub(super) fn delete_captures(&mut self, cx: &mut Cx<'_, Msg>, ids: Vec<CaptureId>) {
        let open = self.id.filter(|id| ids.contains(id));
        if open.is_some() {
            if self.exporting.is_some() {
                self.library_error =
                    Some("Wait for the export to finish, then delete the recording.".into());
                return;
            }
            if let State::Screenshot(viewer) = &mut self.state
                && viewer.conflicted()
            {
                viewer.held_up = Some("Discard them before you delete this capture.");
                return;
            }
        }
        let entries = std::mem::take(&mut self.history.entries);
        let at = entries.iter().position(|e| Some(e.capture.id) == open);
        let (gone, rest): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .partition(|entry| ids.contains(&entry.capture.id));
        if gone.is_empty() {
            self.history.entries = rest;
            return;
        }
        // The one that takes the open one's place in the list, or the last.
        let next = at.and_then(|at| {
            let index = at.min(rest.len().saturating_sub(1));
            rest.get(index).map(|entry| entry.capture.id)
        });
        self.history.replace(rest);
        let due = self.leaving.put(
            gone.iter().map(|entry| entry.capture.id).collect(),
            self.clock.elapsed().as_millis() as u64,
        );
        self.gone = gone;
        self.delete_for_good(cx, due);
        if open.is_some() {
            match next {
                Some(next) => self.select(cx, next),
                None => self.nothing_open(),
            }
        }
        self.offer_undo(cx);
    }

    /// Shows the toast that takes the last deletion back, for as long as that can be done.
    fn offer_undo(&mut self, cx: &mut Cx<'_, Msg>) {
        let Some(until) = self.leaving.until() else {
            return;
        };
        let words = match self.gone.len() {
            1 => "Deleted".into(),
            n => format!("Deleted {n} captures"),
        };
        let until = self.clock + Duration::from_millis(until);
        self.show_toast(cx, Said::new(words, cx.now()).link(Link::Undo, until));
    }

    /// The toast's time is over. When it was another one that came after a deletion, the offer
    /// to undo that comes back for the rest of its time.
    pub(super) fn toast_over(&mut self, cx: &mut Cx<'_, Msg>) {
        if let Some(toast) = &mut self.toast {
            toast.until = None;
        }
        self.finish_leaving(cx);
        self.offer_undo(cx);
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// The library is empty now, or everything in it is on its way out.
    fn nothing_open(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.generation += 1;
        self.id = None;
        self.next_item = None;
        self.shown_from = None;
        self.in_use = None;
        self.publish_selection(None);
        self.state = State::Empty;
    }

    /// Takes the last deletion back.
    pub(super) fn undo_delete(&mut self, cx: &mut Cx<'_, Msg>) {
        let ids = self.leaving.undo();
        self.toast = None;
        if ids.is_empty() {
            return;
        }
        let mut entries = std::mem::take(&mut self.history.entries);
        entries.append(&mut self.gone);
        // The library's own order: newest first.
        entries.sort_by_key(|entry| std::cmp::Reverse((entry.capture.time_ms, entry.capture.id)));
        self.history.replace(entries);
        self.refresh_history(cx);
        if !self.in_library
            && let [id] = ids[..]
        {
            self.select(cx, id);
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// The time to undo a deletion may be over.
    fn finish_leaving(&mut self, cx: &mut Cx<'_, Msg>) {
        let now = self.clock.elapsed().as_millis() as u64;
        let due = self.leaving.due(now);
        if !due.is_empty() {
            self.gone.clear();
            self.delete_for_good(cx, due);
        }
    }

    fn delete_for_good(&mut self, cx: &mut Cx<'_, Msg>, ids: Vec<CaptureId>) {
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let removal = mdcap_library::retention::delete_all(&root, &ids);
            proxy.send(Msg::LibraryChanged(kept_words(&removal)));
        }));
    }

    /// Deletes what still waits, before the window is gone. Nobody can undo it any more.
    pub(super) fn delete_at_close(&mut self) {
        let ids = self.leaving.undo();
        self.gone.clear();
        if let (false, Ok(root)) = (ids.is_empty(), self.root.as_ref()) {
            self.in_use = None;
            let removal = mdcap_library::retention::delete_all(root, &ids);
            if let Some(words) = kept_words(&removal) {
                eprintln!("{words}");
            }
        }
    }

    /// The toast's part of an event: its link, and the pointer over it.
    pub(super) fn toast_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let Some(toast) = &mut self.toast else {
            return false;
        };
        match event {
            Event::PointerMove { x, y } => {
                if toast.pointer(Some((*x, *y))) {
                    cx.request_redraw_all();
                }
                toast.at(*x, *y).is_some()
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => match toast.at(*x, *y) {
                Some(true) => {
                    self.follow_link(cx);
                    true
                }
                Some(false) => true,
                None => false,
            },
            _ => false,
        }
    }

    pub(super) fn follow_link(&mut self, cx: &mut Cx<'_, Msg>) {
        match self.toast.as_ref().and_then(|toast| toast.link.clone()) {
            Some(Link::Undo) => self.undo_delete(cx),
            None => {}
        }
    }

    /// The keys that do the same to every open capture, screenshot or recording.
    pub(super) fn capture_key(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let k = match event {
            Event::MenuKey { repeat: false, .. } => {
                self.editor_menu_key(cx);
                return true;
            }
            Event::Key(k) if !self.closing.requested => k,
            _ => return false,
        };
        self.hide_tip(cx);
        let plain = !k.mods.ctrl && !k.mods.alt && !k.mods.shift;
        let alt = k.mods.alt && !k.mods.ctrl && !k.mods.shift;
        match k.name {
            Some(KeyName::F(6)) if !k.mods.ctrl && !k.mods.alt => {
                self.next_region(cx, k.mods.shift);
            }
            Some(KeyName::F(10)) if k.mods.shift && !k.mods.ctrl && !k.mods.alt => {
                self.editor_menu_key(cx);
            }
            Some(KeyName::Tab) if !k.mods.ctrl && !k.mods.alt => self.tab(cx, k.mods.shift),
            Some(KeyName::Left | KeyName::Right) if plain && self.ring.is_some() => {
                self.tab(cx, k.name == Some(KeyName::Left));
            }
            Some(KeyName::Enter | KeyName::Space) if plain && self.ring.is_some() => {
                if let Some(hit) = self.ring.filter(|_| !k.repeat) {
                    self.activate(cx, hit);
                }
            }
            Some(KeyName::Up | KeyName::Down) if alt || plain => {
                self.select_next(cx, k.name == Some(KeyName::Down));
            }
            Some(KeyName::Enter) if alt && !k.repeat => self.run(cx, Command::Details),
            Some(KeyName::Char('s')) if plain && !k.repeat => self.run(cx, Command::Star),
            Some(KeyName::Delete) if plain && !k.repeat => {
                if self.object_selected() {
                    self.edit(cx, Edit::Delete, false);
                } else if !self.drawing() {
                    self.run(cx, Command::Delete);
                }
            }
            _ => return false,
        }
        true
    }

    // ---- The keyboard's place --------------------------------------------------------------

    /// What the keyboard can be on in the open view, by region: the strip, the bar and the
    /// dock.
    fn regions(&self) -> Vec<Vec<Hit>> {
        let strip = self.id.map_or_else(Vec::new, |id| {
            let library = Hit::Strip(captures::Hit::Library);
            vec![library, Hit::Strip(captures::Hit::Capture(id))]
        });
        let (mut bar, mut dock) = (Vec::new(), Vec::new());
        for (hit, ..) in self.desk.laid.iter().flat_map(|laid| laid.items()) {
            if matches!(hit, Hit::Dock(_)) {
                dock.push(hit);
            } else {
                bar.push(hit);
            }
        }
        // Over a recording the transport stands in the dock's place.
        let film = self.recording_items().into_iter();
        let (time, over): (Vec<_>, Vec<_>) = film.partition(|hit| matches!(hit, Hit::Time(_)));
        bar.extend(over);
        dock.extend(time);
        vec![strip, bar, dock]
    }

    /// `F6`: the search field, the strip, the bar, the picture (where the keys are the tools')
    /// and the dock, in turn.
    fn next_region(&mut self, cx: &mut Cx<'_, Msg>, back: bool) {
        let regions = self.regions();
        const PICTURE: usize = 3;
        let at = if self.search_focused {
            0
        } else {
            match self.ring {
                None => PICTURE,
                Some(ring) => {
                    let place = regions.iter().position(|region| region.contains(&ring));
                    [1, 2, 4][place.unwrap_or(1)]
                }
            }
        };
        let mut to = at;
        loop {
            to = if back { (to + 4) % 5 } else { (to + 1) % 5 };
            let first = match to {
                0 | PICTURE => None,
                1 => regions[0].last(),
                2 => regions[1].first(),
                _ => regions[2].first(),
            };
            if first.is_some() || to == 0 || to == PICTURE {
                self.focus_search(cx, to == 0);
                self.ring = first.copied();
                break;
            }
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// `Tab` goes round the region the keyboard is in; from the picture it goes to the bar.
    fn tab(&mut self, cx: &mut Cx<'_, Msg>, back: bool) {
        let regions = self.regions();
        let here = self.ring.and_then(|ring| {
            let region = regions.iter().find(|region| region.contains(&ring))?;
            let at = region.iter().position(|hit| *hit == ring)?;
            let step = if back { region.len() - 1 } else { 1 };
            region.get((at + step) % region.len()).copied()
        });
        let ends = &regions[1];
        let start = if back { ends.last() } else { ends.first() };
        self.ring = here.or(start.copied());
        cx.accessibility_changed();
        cx.request_redraw_all();
    }
}

/// Why captures the user deleted are still there, when some are.
fn kept_words(removal: &mdcap_library::retention::Removal) -> Option<String> {
    let (_, why) = removal.kept.first()?;
    Some(match removal.kept.len() {
        1 => format!("Not deleted: {why}"),
        n => format!("{n} captures were not deleted: {why}"),
    })
}

/// A Markdown image link to a file, which works from any document on this PC.
fn markdown_link(title: &str, path: &Path) -> String {
    let title: String = title
        .chars()
        .flat_map(|c| {
            matches!(c, '[' | ']' | '\\')
                .then_some('\\')
                .into_iter()
                .chain([c])
        })
        .collect();
    let mut target = String::from("file:///");
    for c in path.display().to_string().replace('\\', "/").chars() {
        match c {
            ' ' => target.push_str("%20"),
            '%' => target.push_str("%25"),
            '(' => target.push_str("%28"),
            ')' => target.push_str("%29"),
            '#' => target.push_str("%23"),
            c => target.push(c),
        }
    }
    format!("![{title}]({target})")
}

fn row_name(pick: Pick) -> String {
    format!("menu-{pick:?}")
}

/// Where a menu hangs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Place {
    At(f32, f32),
    /// Under a button, its right edge the button's.
    Under(Rect),
    /// Over a cell of the dock.
    Over(Rect),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotation::Tool;

    #[test]
    fn every_command_has_a_name_and_no_two_share_a_key() {
        let mut keys = Vec::new();
        for command in Command::ALL {
            let face = command.face();
            assert!(!face.label.is_empty());
            assert!(
                command
                    .tip()
                    .starts_with(face.label.trim_end_matches('\u{2026}'))
            );
            if !face.key.is_empty() {
                assert!(command.tip().ends_with(face.key));
                assert!(!keys.contains(&face.key), "{}", face.key);
                keys.push(face.key);
            }
        }
        assert_eq!(Command::SaveAs.tip(), "Save as \u{b7} Ctrl+S");
        assert_eq!(Command::DragOut.tip(), "Drag out");
    }

    #[test]
    fn a_link_names_the_file_so_that_markdown_reads_it_whole() {
        let path = Path::new("C:\\Users\\Me\\My shots\\a (1).png");
        assert_eq!(
            markdown_link("Orders [new]", path),
            "![Orders \\[new\\]](file:///C:/Users/Me/My%20shots/a%20%281%29.png)"
        );
    }

    #[test]
    fn a_deletion_that_failed_says_why_and_one_that_did_not_says_nothing() {
        use mdcap_library::retention::Removal;
        let id = CaptureId::new(1, 1);
        let mut removal = Removal {
            deleted: vec![id],
            ..Removal::default()
        };
        assert_eq!(kept_words(&removal), None);
        removal.kept = vec![(id, "it is open in an editor".into())];
        let words = kept_words(&removal).unwrap();
        assert_eq!(words, "Not deleted: it is open in an editor");
    }

    #[test]
    fn no_key_of_a_command_is_a_tools() {
        for command in Command::ALL {
            let key = command.face().key;
            if let [ch] = key.chars().collect::<Vec<_>>()[..] {
                assert_eq!(Tool::key(ch.to_ascii_lowercase(), false), None, "{key}");
            }
        }
    }

    fn ids(rows: Vec<MarkedItem<Pick>>) -> Vec<(Pick, bool)> {
        let menu = Menu::new_marked(rows, 0., 0., false);
        let rows = menu.items.iter();
        rows.map(|item| (item.id, item.enabled)).collect()
    }

    #[test]
    fn a_menu_offers_nothing_a_view_only_capture_or_one_without_a_copy_cannot_do() {
        let locked = Can::default();
        let free = Can {
            deliver: true,
            path: true,
            ..locked
        };
        for rows in [more_rows, thumb_rows, picture_rows] {
            assert!(ids(rows(free)).iter().all(|(_, enabled)| *enabled));
            for (pick, enabled) in ids(rows(locked)) {
                let Pick::Do(command) = pick else {
                    panic!("{pick:?}")
                };
                let path = matches!(command, Command::CopyPath | Command::CopyLink);
                assert_eq!(enabled, !command.delivers() && !path, "{command:?}");
            }
        }
        // Deleting is the last row of both menus that offer it.
        for rows in [more_rows(free), thumb_rows(free)] {
            assert_eq!(ids(rows).pop(), Some((Pick::Do(Command::Delete), true)));
        }
    }
}
