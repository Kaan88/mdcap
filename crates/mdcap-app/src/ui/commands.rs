//! What can be done with a capture: one table of names, keys and icons, read by the menus, the
//! tooltips and the accessible names of every view, so that a thing is called the same
//! everywhere; how an open menu takes events; and the menus and keys of the views that show one
//! capture.
//!
//! A feature that is not in the program yet has no row here. Its place: further export formats
//! after [`Command::SaveAs`].

use super::{look::S1, parts::icons, *};
use crate::annotation::Command as Edit;
use mdcap_draw::icons as tools;
use mdshared_ui::{
    a11y::{self, accesskit::NodeId},
    menu::{Item, MarkedItem},
    submenu::Outcome,
};
use viewer::Hit;

/// Something the user can ask for. [`Command::face`] is its row in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    /// Show the capture in a view of its own.
    Open,
    Star,
    /// Read the text of the picture, or leave that mode again.
    Text,
    DragOut,
    SaveAs,
    Copy,
    /// Writes what is kept of a recording to a file; while it does, gives that up.
    Export,
    ChatCopy,
    CopyFile,
    CopyPath,
    CopyLink,
    /// Keep the picture on the screen, over the other windows.
    Pin,
    ShowInFolder,
    ZoomOut,
    ZoomIn,
    Fit,
    ActualSize,
    /// Show or hide the pointer that was captured with the picture.
    Pointer,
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
    const ALL: [Self; 23] = [
        Self::Open,
        Self::Star,
        Self::Text,
        Self::DragOut,
        Self::SaveAs,
        Self::Copy,
        Self::Export,
        Self::ChatCopy,
        Self::CopyFile,
        Self::CopyPath,
        Self::CopyLink,
        Self::Pin,
        Self::ShowInFolder,
        Self::ZoomOut,
        Self::ZoomIn,
        Self::Fit,
        Self::ActualSize,
        Self::Pointer,
        Self::Details,
        Self::Delete,
        Self::More,
        Self::Retry,
        Self::Discard,
    ];

    pub fn face(self) -> Face {
        let (label, key, icon) = match self {
            Self::Open => ("Open", "Enter", glyph::OPEN),
            Self::Star => ("Star", "S", icons::STAR),
            Self::Text => ("Text", "Ctrl+T", tools::TEXT_SCAN),
            Self::DragOut => ("Drag out", "", tools::GRIP),
            Self::SaveAs => ("Save as\u{2026}", "Ctrl+S", glyph::SAVE_AS),
            Self::Copy => ("Copy", "Ctrl+C", glyph::COPY),
            Self::Export => ("Export", "", glyph::DOWNLOAD),
            Self::ChatCopy => ("Export a chat copy", "", glyph::DOWNLOAD),
            Self::CopyFile => ("Copy as a file", "Ctrl+Shift+C", tools::COPY_FILE),
            Self::CopyPath => ("Copy path", "", ""),
            Self::CopyLink => ("Copy Markdown link", "", ""),
            Self::Pin => ("Pin to the screen", "P", glyph::PIN),
            Self::ShowInFolder => ("Show in the folder", "", glyph::FOLDER_OPEN),
            Self::ZoomOut => ("Zoom out", "Ctrl+\u{2212}", glyph::ZOOM_OUT),
            Self::ZoomIn => ("Zoom in", "Ctrl++", glyph::ZOOM),
            Self::Fit => ("Fit to the window", "Ctrl+0", tools::FIT),
            Self::ActualSize => ("Actual size", "Ctrl+1", ""),
            Self::Pointer => ("Show or hide the pointer", "", tools::POINTER),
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
        self.tip_as(self.face().label)
    }

    /// The tooltip with another name: what it would do now.
    pub fn tip_as(self, label: &str) -> String {
        let key = self.face().key;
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
            Self::DragOut | Self::SaveAs | Self::Copy | Self::CopyFile | Self::Pin
        )
    }

    /// Its row in a menu, which answers with `pick`.
    pub fn row_as<T>(self, pick: T) -> Item<T> {
        let Face { label, key, icon } = self.face();
        Item::new(pick, label).hint(key).icon(icon)
    }

    fn row(self) -> Item<Pick> {
        self.row_as(Pick::Do(self))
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
    /// A row over recognised text.
    Text(text::Spot),
    /// The installed language at this place, to read the text in.
    Language(usize),
}

/// What a capture allows now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Can {
    /// Its picture may leave: Copy, Save as, Drag out.
    pub deliver: bool,
    /// Its files are there.
    pub files: bool,
    pub starred: bool,
    pub recording: bool,
    /// Its picture can be pinned to the screen.
    pub pin: bool,
    /// A recording export is currently running.
    pub exporting: bool,
}

/// The words of a star's button or row.
pub(super) fn star_words(starred: bool) -> &'static str {
    if starred {
        "Remove the star"
    } else {
        Command::Star.face().label
    }
}

fn sharing<T>(can: Can, pick: fn(Command) -> T) -> Vec<MarkedItem<T>> {
    let row = |command: Command, on| command.row_as(pick(command)).enabled(on).into();
    vec![
        row(Command::CopyFile, can.deliver),
        row(Command::CopyPath, can.files),
        row(Command::CopyLink, can.files),
    ]
}

/// The bar's More menu: everything that is not worth a button.
pub(super) fn more_rows(can: Can) -> Vec<MarkedItem<Pick>> {
    let mut rows = sharing(can, Pick::Do);
    let folder = Command::ShowInFolder.row();
    if can.recording {
        rows.push(
            Command::ChatCopy
                .row()
                .enabled(can.deliver && !can.exporting)
                .sep()
                .into(),
        );
        rows.push(folder.into());
    } else {
        rows.push(Command::Pin.row().enabled(can.pin).sep().into());
        rows.push(folder.into());
        rows.push(Command::Fit.row().sep().into());
        rows.push(Command::ActualSize.row().into());
        rows.push(Command::Pointer.row().enabled(can.deliver).sep().into());
    }
    rows.push(Command::Details.row().sep().into());
    rows.push(Command::Delete.row().sep().danger());
    rows
}

/// The menu of captures: a thumbnail's in the strip, a tile's or the selection's in the Library.
/// `pick` makes a command the menu's own answer; `open` says whether Open can be used where it
/// is offered.
pub(super) fn capture_rows<T>(
    can: Can,
    open: Option<bool>,
    pick: fn(Command) -> T,
) -> Vec<MarkedItem<T>> {
    let row = |command: Command| command.row_as(pick(command));
    let mut rows = Vec::new();
    let mut copy = row(Command::Copy).enabled(can.deliver);
    if let Some(open) = open {
        rows.push(row(Command::Open).enabled(open).into());
        copy = copy.sep();
    }
    rows.push(copy.into());
    rows.extend(sharing(can, pick));
    rows.push(row(Command::SaveAs).enabled(can.deliver).sep().into());
    let mut star = row(Command::Star);
    star.label = star_words(can.starred).into();
    rows.push(row(Command::Pin).enabled(can.pin).sep().into());
    rows.push(star.into());
    rows.push(row(Command::ShowInFolder).enabled(can.files).into());
    rows.push(row(Command::Delete).sep().danger());
    rows
}

/// The menu of the picture, with nothing selected on it.
pub(super) fn picture_rows(can: Can) -> Vec<MarkedItem<Pick>> {
    let mut text = Command::Text.row().enabled(can.deliver);
    text.label = "Copy text".into();
    vec![
        Command::Copy.row().enabled(can.deliver).into(),
        Command::SaveAs.row().enabled(can.deliver).into(),
        text.into(),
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
            let crate::annotation::DockKey::Do(command) = item.key? else {
                return None;
            };
            let Edit::Tool(tool) = command else {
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
        Event::PointerLeave | Event::Release { .. } | Event::MenuKey { .. } => Outcome::Nothing,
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
            Pick::Text(spot) => self.text_press(cx, spot),
            Pick::Language(index) => self.text_language(cx, index),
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
            // What points at files needs no picture.
            Command::CopyPath | Command::CopyLink | Command::ShowInFolder => {
                self.take_out(cx, command, self.id.into_iter().collect());
            }
            // A recording leaves as the file it is.
            Command::DragOut if self.can().recording => {
                self.drag_out(cx, self.id.into_iter().collect());
            }
            // A film does not stand still on the screen.
            Command::Pin if self.can().recording => {}
            command if command.delivers() && self.can().recording => {
                self.take_out(cx, command, self.id.into_iter().collect());
            }
            Command::Export => self.export(cx, false),
            Command::ChatCopy => {
                if self.exporting.is_none() {
                    self.export(cx, true);
                }
            }
            command => self.screenshot_command(cx, command),
        }
        cx.request_redraw_all();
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
        if self.text_key(cx, k) || self.undo_key(cx, k) {
            return true;
        }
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

    /// What the keyboard can be on in the open view, by region: the strip, the bar, the dock and
    /// the text mode's review.
    fn regions(&self, cx: &Cx<'_, Msg>) -> Vec<Vec<Hit>> {
        // A narrow window has no strip.
        let open = self.id.filter(|_| self.rects(cx).left.is_some());
        let strip = open.map_or_else(Vec::new, |id| {
            let library = Hit::Strip(captures::Hit::Library);
            vec![library, Hit::Strip(captures::Hit::Capture(id))]
        });
        let (mut bar, mut dock, mut review) = (Vec::new(), Vec::new(), Vec::new());
        for (hit, ..) in self.desk.laid.iter().flat_map(|laid| laid.items()) {
            match hit {
                Hit::Dock(_) => dock.push(hit),
                Hit::Text(spot) if spot.on_bar() => dock.push(hit),
                Hit::Text(_) => review.push(hit),
                _ => bar.push(hit),
            }
        }
        // Over a recording the transport stands in the dock's place.
        let film = self.recording_items().into_iter();
        let (time, over): (Vec<_>, Vec<_>) = film.partition(|hit| matches!(hit, Hit::Time(_)));
        bar.extend(over);
        dock.extend(time);
        vec![strip, bar, dock, review]
    }

    /// `F6`: the search field, the strip, the bar, the picture (where the keys are the tools')
    /// the dock and the text mode's review, in turn.
    pub(super) fn next_region(&mut self, cx: &mut Cx<'_, Msg>, back: bool) {
        let regions = self.regions(cx);
        const PICTURE: usize = 3;
        let at = if self.search_focused {
            0
        } else {
            match self.ring {
                None => PICTURE,
                Some(ring) => {
                    let place = regions.iter().position(|region| region.contains(&ring));
                    [1, 2, 4, 5][place.unwrap_or(1)]
                }
            }
        };
        let mut to = at;
        loop {
            to = if back { (to + 5) % 6 } else { (to + 1) % 6 };
            let first = match to {
                0 | PICTURE => None,
                1 => regions[0].last(),
                2 => regions[1].first(),
                4 => regions[2].first(),
                _ => regions[3].first(),
            };
            if first.is_some() || to == 0 || to == PICTURE {
                self.focus_search(cx, to == 0);
                self.ring = first.copied();
                break;
            }
        }
        self.show_ring();
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// `Tab` goes round the region the keyboard is in; from the picture it goes to the bar.
    pub(super) fn tab(&mut self, cx: &mut Cx<'_, Msg>, back: bool) {
        let regions = self.regions(cx);
        let here = self.ring.and_then(|ring| {
            let region = regions.iter().find(|region| region.contains(&ring))?;
            let at = region.iter().position(|hit| *hit == ring)?;
            let step = if back { region.len() - 1 } else { 1 };
            region.get((at + step) % region.len()).copied()
        });
        let ends = &regions[1];
        let start = if back { ends.last() } else { ends.first() };
        self.ring = here.or(start.copied());
        self.show_ring();
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// Scrolls what the keyboard is on into view, where it is of the text mode's review.
    fn show_ring(&mut self) {
        if let (Some(Hit::Text(spot)), State::Screenshot(viewer)) = (self.ring, &mut self.state)
            && let Some(reading) = &mut viewer.text
        {
            reading.panel.wanted = Some(text::Wanted::Spot(spot));
        }
    }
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
    fn a_screenshot_is_pinned_from_both_menus_and_a_recording_from_none() {
        let shot = Can {
            deliver: true,
            files: true,
            pin: true,
            ..Can::default()
        };
        let film = Can {
            recording: true,
            pin: false,
            ..shot
        };
        let pin = |rows| {
            let mut rows = ids(rows).into_iter();
            rows.find(|(pick, _)| *pick == Pick::Do(Command::Pin))
                .map(|(_, enabled)| enabled)
        };
        assert_eq!(pin(more_rows(shot)), Some(true));
        assert_eq!(pin(capture_rows(shot, None, Pick::Do)), Some(true));
        assert_eq!(pin(more_rows(film)), None);
        let chat = (Pick::Do(Command::ChatCopy), true);
        assert!(ids(more_rows(film)).contains(&chat));
        assert!(
            ids(more_rows(Can {
                exporting: true,
                ..film
            }))
            .contains(&(Pick::Do(Command::ChatCopy), false))
        );
        assert!(!ids(more_rows(shot)).contains(&chat));
        assert_eq!(pin(capture_rows(film, None, Pick::Do)), Some(false));
        assert_eq!(Command::Pin.tip(), "Pin to the screen \u{b7} P");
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
    fn a_menu_offers_nothing_a_view_only_capture_or_one_without_files_cannot_do() {
        let locked = Can::default();
        let free = Can {
            deliver: true,
            files: true,
            pin: true,
            ..locked
        };
        let thumb_rows = |can| capture_rows(can, None, Pick::Do);
        for rows in [more_rows, thumb_rows, picture_rows] {
            assert!(ids(rows(free)).iter().all(|(_, enabled)| *enabled));
            for (pick, enabled) in ids(rows(locked)) {
                let Pick::Do(command) = pick else {
                    panic!("{pick:?}")
                };
                let points = matches!(
                    command,
                    Command::CopyPath | Command::CopyLink | Command::ShowInFolder
                );
                let expected = !command.delivers() && !points;
                assert!(
                    enabled == expected
                        || matches!(
                            command,
                            Command::ShowInFolder | Command::Pointer | Command::Text
                        ),
                    "{command:?}"
                );
            }
        }
        // Deleting is the last row of both menus that offer it.
        for rows in [more_rows(free), thumb_rows(free)] {
            assert_eq!(ids(rows).pop(), Some((Pick::Do(Command::Delete), true)));
        }
    }
}
